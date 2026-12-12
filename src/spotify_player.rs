//! Direct Spotify playback (librespot), for accounts signed in for it with a Spotify
//! app Client ID: Spotify's own audio, Premium or ad-supported free tier as the account
//! allows. Decoded samples arrive through a sink into the app's normal audio engine
//! ([`LiveSource`]), so volume, EQ, seeking and the progress bar all keep working;
//! when Spotify refuses a track (a free account it won't play), playback ends at once
//! and the backend falls back to the YouTube-matched track.
//!
//! Setup mirrors Spotifast's: the listener registers an app at
//! developer.spotify.com with redirect URI [`REDIRECT_URI`], pastes its Client ID into
//! Settings › Connections, and signs in in the browser. The refresh token is kept in
//! the credential vault beside the Spotify `sp_dc` cookie.

use std::collections::VecDeque;
use std::num::NonZero;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use librespot_core::{SpotifyUri, authentication::Credentials, config::SessionConfig, session::Session};
use librespot_oauth::{OAuthClient, OAuthClientBuilder, OAuthToken};
use librespot_playback::{
    audio_backend::{Sink, SinkError, SinkResult},
    config::{Bitrate, PlayerConfig},
    convert::Converter,
    decoder::AudioPacket,
    mixer::NoOpVolume,
    player::{Player, PlayerEvent},
};

/// Vault keys for the playback sign-in (Settings › Connections).
pub const VAULT_CLIENT_ID: &str = "spotify playback client_id";
pub const VAULT_REFRESH: &str = "spotify playback refresh";
/// The redirect URI the listener's Spotify app must register.
pub const REDIRECT_URI: &str = "http://127.0.0.1:8989/login";
const SCOPES: [&str; 4] = ["streaming", "user-read-playback-state", "user-modify-playback-state", "user-read-currently-playing"];
/// About two seconds of stereo samples: the sink blocks past this, which is also what
/// pausing the app's engine does once the buffer fills.
const CAP_SAMPLES: usize = 44_100 * 2 * 2;

/// The listener's playback sign-in, read from the vault.
pub fn saved_creds(data_dir: &Path) -> Option<(String, String)> {
    let client_id = crate::vault::get(VAULT_CLIENT_ID, data_dir)?;
    let refresh = crate::vault::get(VAULT_REFRESH, data_dir)?;
    Some((String::from_utf8(client_id).ok()?, String::from_utf8(refresh).ok()?))
}

/// Whether a playback sign-in is saved (any account tier).
pub fn signed_in(data_dir: &Path) -> bool {
    saved_creds(data_dir).is_some()
}

fn oauth_client(client_id: &str) -> Result<OAuthClient> {
    OAuthClientBuilder::new(client_id, REDIRECT_URI, SCOPES.to_vec())
        .open_in_browser()
        .build()
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// The browser sign-in: opens Spotify, listens on the loopback redirect, and returns
/// the token. Blocking (it waits for the browser); run it off the async runtime.
pub fn sign_in_blocking(client_id: &str) -> Result<OAuthToken> {
    oauth_client(client_id)?.get_access_token().map_err(|e| anyhow::anyhow!("{e}"))
}

/// Who the access token belongs to, and whether it is Premium, from Spotify's Web API.
pub async fn account_info(access_token: &str) -> Result<(String, bool)> {
    let http = crate::proxy::apply(reqwest::Client::builder())
        .timeout(Duration::from_secs(15))
        .build()?;
    let me: serde_json::Value = http
        .get("https://api.spotify.com/v1/me")
        .bearer_auth(access_token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let name = me["display_name"].as_str().unwrap_or_default().to_owned();
    let premium = me["product"].as_str() == Some("premium");
    Ok((name, premium))
}

/// The folders librespot may play local files from: the user's Local files folders,
/// or the Music folder when none are set (the same choice the library page makes).
fn local_dirs(data_dir: &Path) -> Vec<std::path::PathBuf> {
    #[derive(serde::Deserialize)]
    struct DirsFile {
        dirs: Vec<std::path::PathBuf>,
    }
    if let Ok(text) = std::fs::read_to_string(data_dir.join("local-dirs.json"))
        && let Ok(f) = serde_json::from_str::<DirsFile>(&text)
    {
        let dirs: Vec<_> = f.dirs.into_iter().filter(|p| p.is_dir()).collect();
        if !dirs.is_empty() {
            return dirs;
        }
    }
    directories::UserDirs::new()
        .and_then(|u| u.audio_dir().map(|p| p.to_path_buf()))
        .filter(|p| p.is_dir())
        .into_iter()
        .collect()
}

/// Decoded samples on their way to the audio engine, shared by the sink, the engine's
/// event reader, and the [`LiveSource`] being played.
pub struct LiveShared {
    inner: Mutex<LiveInner>,
    ready: Condvar,
}

struct LiveInner {
    queue: VecDeque<Vec<f32>>,
    queued: usize,
    generation: u64,
    ended: bool,
    failed: Option<String>,
    duration_ms: Option<u32>,
    cancelled: bool,
}

impl LiveShared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(LiveInner { queue: VecDeque::new(), queued: 0, generation: 0, ended: false, failed: None, duration_ms: None, cancelled: false }),
            ready: Condvar::new(),
        })
    }

    /// Start a track (or a seek): everything decoded for the old spot is dropped, and
    /// whatever the sink decoded before this reads as the wrong generation.
    fn reset(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.generation += 1;
        inner.queue.clear();
        inner.queued = 0;
        inner.ended = false;
        inner.failed = None;
        inner.duration_ms = None;
        inner.cancelled = false;
        self.ready.notify_all();
    }

    fn fail(&self, msg: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.failed = Some(msg.to_owned());
        self.ready.notify_all();
    }

    fn finish(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.ended = true;
        self.ready.notify_all();
    }

    fn set_duration(&self, ms: u32) {
        self.inner.lock().unwrap().duration_ms = Some(ms);
    }

    fn cancel(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.cancelled = true;
        self.ready.notify_all();
    }

    /// Queue one decoded packet, waiting out the buffer cap. A reset or a dropped
    /// source drops the packet instead of waiting forever.
    fn push(&self, samples: Vec<f32>) {
        let mut inner = self.inner.lock().unwrap();
        let generation = inner.generation;
        while inner.generation == generation && !inner.cancelled && inner.queued >= CAP_SAMPLES {
            let (guard, _) = self.ready.wait_timeout(inner, Duration::from_millis(100)).unwrap();
            inner = guard;
        }
        if inner.generation != generation || inner.cancelled {
            return;
        }
        inner.queued += samples.len();
        inner.queue.push_back(samples);
        self.ready.notify_all();
    }

    /// The next packet, once one is decoded; `None` at the track's end or on refusal.
    fn pop(&self) -> Option<Vec<f32>> {
        let mut inner = self.inner.lock().unwrap();
        loop {
            if let Some(p) = inner.queue.pop_front() {
                let dropped = p.len();
                inner.queued = inner.queued.saturating_sub(dropped);
                self.ready.notify_all();
                return Some(p);
            }
            if inner.ended || inner.failed.is_some() || inner.cancelled {
                return None;
            }
            inner = self.ready.wait(inner).unwrap();
        }
    }

    /// Wait for the first packet of a load: a refusal or a stall errors here, so the
    /// backend can fall back before the play button claims anything is playing.
    fn wait_ready(&self, timeout: Duration) -> Result<()> {
        let deadline = std::time::Instant::now() + timeout;
        let mut inner = self.inner.lock().unwrap();
        loop {
            if !inner.queue.is_empty() {
                return Ok(());
            }
            if let Some(f) = &inner.failed {
                bail!("{f}");
            }
            if inner.ended || inner.cancelled {
                bail!("Spotify playback ended before it started");
            }
            let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) else {
                bail!("Spotify took too long to start");
            };
            let (guard, _) = self.ready.wait_timeout(inner, left).unwrap();
            inner = guard;
        }
    }

    fn duration(&self) -> Option<Duration> {
        self.inner.lock().unwrap().duration_ms.map(|ms| Duration::from_millis(ms as u64))
    }
}

/// librespot's sink: decoded packets land in [`LiveShared`] for the engine to play.
struct ChannelSink {
    shared: Arc<LiveShared>,
}

impl Sink for ChannelSink {
    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        let samples = packet.samples().map_err(|e| SinkError::OnWrite(e.to_string()))?;
        let data: Vec<f32> = converter.f64_to_f32(samples).to_vec();
        if !data.is_empty() {
            self.shared.push(data);
        }
        Ok(())
    }
}

/// The one librespot player, built on first direct playback and signing out.
pub struct Engine {
    player: Arc<Player>,
    shared: Arc<LiveShared>,
}

static ENGINE: Mutex<Option<Arc<Engine>>> = Mutex::new(None);

/// The running engine, if a direct play has built it.
pub fn engine() -> Option<Arc<Engine>> {
    ENGINE.lock().unwrap().clone()
}

/// Forget the engine (signing out): stops librespot and drops the session with it.
pub fn shutdown() {
    if let Some(e) = ENGINE.lock().unwrap().take() {
        e.player.stop();
    }
}

/// Connect (once) as the signed-in playback account and start the player. Callers run
/// this on the network runtime so the player-event reader lives there too.
pub async fn ensure(data_dir: &Path) -> Result<Arc<Engine>> {
    if let Some(e) = engine() {
        return Ok(e);
    }
    let (client_id, refresh) = saved_creds(data_dir).context("Spotify playback is not signed in")?;
    let oauth = oauth_client(&client_id)?;
    let token = oauth.refresh_token_async(&refresh).await.map_err(|e| anyhow::anyhow!("{e}"))?;
    if !token.refresh_token.is_empty() && token.refresh_token != refresh {
        let _ = crate::vault::set(VAULT_REFRESH, data_dir, token.refresh_token.as_bytes());
    }
    let session_config = SessionConfig { client_id: client_id.clone(), ..Default::default() };
    let session = Session::new(session_config, None);
    session
        .connect(Credentials::with_access_token(&token.access_token), false)
        .await
        .map_err(|e| anyhow::anyhow!("connecting to Spotify: {e}"))?;
    let shared = LiveShared::new();
    let sink_shared = shared.clone();
    let player_config = PlayerConfig { bitrate: Bitrate::Bitrate320, local_file_directories: local_dirs(data_dir), ..Default::default() };
    let player = Player::new(player_config, session, Box::new(NoOpVolume), move || Box::new(ChannelSink { shared: sink_shared.clone() }) as Box<dyn Sink>);
    let engine = Arc::new(Engine { player, shared });
    // What the player reports, in the buffer's terms: a track's length, its end, and
    // Spotify refusing it (the word for a free account it will not play).
    let (shared_ev, mut events) = (engine.shared.clone(), engine.player.get_player_event_channel());
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            match event {
                PlayerEvent::TrackChanged { audio_item } => shared_ev.set_duration(audio_item.duration_ms),
                PlayerEvent::Unavailable { .. } => shared_ev.fail(crate::tr!("spotify-refused")),
                PlayerEvent::EndOfTrack { .. } => shared_ev.finish(),
                _ => {}
            }
        }
    });
    let mut slot = ENGINE.lock().unwrap();
    if let Some(e) = slot.clone() {
        return Ok(e);
    }
    *slot = Some(engine.clone());
    Ok(engine)
}

/// Load a track on the engine and wait for its first samples.
pub fn open(engine: &Arc<Engine>, uri: &str, at: Duration) -> Result<LiveSource> {
    let parsed = SpotifyUri::from_uri(uri).map_err(|e| anyhow::anyhow!("{e}"))?;
    engine.shared.reset();
    engine.player.load(parsed, true, at.as_millis().min(u32::MAX as u128) as u32);
    engine.shared.wait_ready(Duration::from_secs(20))?;
    Ok(LiveSource { buffer: BufferSource::new(engine.shared.clone()), engine: engine.clone() })
}

/// One track's decoded samples as a rodio source: the engine plays it exactly like a
/// downloaded file, seeking included (the seek goes to librespot, the buffer resets).
pub struct LiveSource {
    engine: Arc<Engine>,
    buffer: BufferSource,
}

impl Drop for LiveSource {
    fn drop(&mut self) {
        // Unblocks a sink waiting out the buffer cap; the next load resets this.
        self.engine.shared.cancel();
    }
}

impl Iterator for LiveSource {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<rodio::Sample> {
        self.buffer.next()
    }
}

impl rodio::Source for LiveSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> rodio::ChannelCount {
        NonZero::new(2).unwrap()
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        NonZero::new(44_100).unwrap()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.engine.shared.duration()
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.buffer.clear();
        self.engine.shared.reset();
        self.engine.player.seek(pos.as_millis().min(u32::MAX as u128) as u32);
        Ok(())
    }
}

/// The reading half of a live track: what the sink wrote, in order, to its end.
/// Split out so it can be tested with no Spotify session behind it.
pub struct BufferSource {
    shared: Arc<LiveShared>,
    packet: Vec<f32>,
    pos: usize,
}

impl BufferSource {
    fn new(shared: Arc<LiveShared>) -> Self {
        Self { shared, packet: Vec::new(), pos: 0 }
    }

    fn clear(&mut self) {
        self.packet.clear();
        self.pos = 0;
    }
}

impl Iterator for BufferSource {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<rodio::Sample> {
        while self.pos >= self.packet.len() {
            self.packet = self.shared.pop()?;
            self.pos = 0;
        }
        let sample = self.packet[self.pos];
        self.pos += 1;
        Some(sample)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_source_plays_what_the_sink_writes_until_the_end() {
        let shared = LiveShared::new();
        shared.push(vec![0.5, -0.5, 0.25, -0.25]);
        shared.push(vec![1.0, -1.0]);
        shared.finish();
        let mut src = BufferSource::new(shared);
        let got: Vec<f32> = src.by_ref().collect();
        assert_eq!(got, [0.5, -0.5, 0.25, -0.25, 1.0, -1.0]);
    }

    #[test]
    fn a_reset_drops_the_old_tracks_packets() {
        let shared = LiveShared::new();
        shared.push(vec![9.0, 9.0]);
        shared.reset();
        shared.push(vec![0.5]);
        shared.finish();
        let mut src = BufferSource::new(shared);
        assert_eq!(src.next(), Some(0.5));
        assert_eq!(src.next(), None);
    }

    #[test]
    fn a_refusal_is_the_end_not_a_hang() {
        let shared = LiveShared::new();
        shared.fail("refused");
        assert!(shared.wait_ready(Duration::from_secs(1)).is_err());
        let mut src = BufferSource::new(shared);
        assert_eq!(src.next(), None);
    }
}

//! Local music on this computer: folders of audio files scanned into tracks
//! (played from their files, signed out too), and playlists made here rather
//! than on YouTube Music. Purely local storage: two small JSON files in the
//! data folder (`local-dirs.json`, `local-playlists.json`).

use std::path::{Path, PathBuf};

use super::App;
use crate::model::{Link, Track};

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct LocalPlaylist {
    pub id: String,
    pub name: String,
    pub tracks: Vec<Track>,
}

pub struct Store {
    pub list: Vec<LocalPlaylist>,
}

fn playlists_path() -> PathBuf {
    crate::data_dir().join("local-playlists.json")
}

fn dirs_path() -> PathBuf {
    crate::data_dir().join("local-dirs.json")
}

#[derive(serde::Serialize, serde::Deserialize)]
struct DirsFile {
    dirs: Vec<PathBuf>,
}

/// The listener's local music folders, or the Music folder when none are set.
pub(super) fn load_dirs() -> Vec<PathBuf> {
    if let Ok(text) = std::fs::read_to_string(dirs_path())
        && let Ok(f) = serde_json::from_str::<DirsFile>(&text)
    {
        let dirs: Vec<PathBuf> = f.dirs.into_iter().filter(|p| p.is_dir()).collect();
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

pub(super) fn save_dirs(dirs: &[PathBuf]) {
    let path = dirs_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string(&DirsFile { dirs: dirs.to_vec() }) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

pub(super) fn load_dirs_text() -> String {
    load_dirs()
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

impl Store {
    pub(super) fn load() -> Self {
        let list = std::fs::read_to_string(playlists_path())
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<LocalPlaylist>>(&text).ok())
            .unwrap_or_default();
        Self { list }
    }

    fn save(&self) {
        let path = playlists_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string(&self.list) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

fn track_from_file(path: &Path) -> Track {
    use lofty::prelude::*;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Unknown").to_owned();
    let (mut title, mut artist, mut album, mut secs) = (stem, String::new(), String::new(), 0u32);
    if let Ok(tagged) = lofty::read_from_path(path) {
        secs = tagged.properties().duration().as_secs() as u32;
        if let Some(tag) = tagged.primary_tag() {
            if let Some(t) = tag.title()
                && !t.is_empty()
            {
                title = t.into_owned();
            }
            if let Some(a) = tag.artist() {
                artist = a.into_owned();
            }
            if let Some(a) = tag.album() {
                album = a.into_owned();
            }
        }
    }
    if artist.is_empty()
        && let Some(pos) = title.rfind(" - ")
    {
        artist = title[..pos].to_owned();
        title = title[pos + 3..].to_owned();
    }
    Track {
        id: format!("local:{}", path.display()),
        title,
        artists: if artist.is_empty() { Vec::new() } else { vec![Link { name: artist, id: None }] },
        album: if album.is_empty() { None } else { Some(Link { name: album, id: None }) },
        duration: if secs > 0 { Some(secs) } else { None },
        ..Default::default()
    }
}

/// Every playable audio file under `dirs`, tagged where the file carries tags.
pub(super) fn scan(dirs: &[PathBuf]) -> Vec<Track> {
    // Only what the decoder can actually open (no WMA decoder exists in Symphonia).
    const EXTS: [&str; 9] = ["mp3", "m4a", "aac", "flac", "ogg", "opus", "wav", "aiff", "aif"];
    fn walk(dir: &Path, out: &mut Vec<Track>, depth: u32) {
        if depth > 6 || out.len() > 5000 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out, depth + 1);
            } else if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| EXTS.iter().any(|x| x.eq_ignore_ascii_case(e)))
            {
                out.push(track_from_file(&path));
            }
        }
    }
    let mut out = Vec::new();
    for dir in dirs {
        walk(dir, &mut out, 0);
    }
    out.sort_by(|a, b| a.artist_line().cmp(&b.artist_line()).then_with(|| a.title.cmp(&b.title)));
    out
}

impl App {
    /// Parses the Settings › Downloads folder list text into the folders in use.
    pub(super) fn local_apply_dirs_text(&mut self) {
        self.local_dirs = self
            .local_dirs_text
            .lines()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        save_dirs(&self.local_dirs);
        self.local_tracks = None;
        self.toast(crate::tr!("local-folders-saved"));
    }

    pub(super) fn local_create(&mut self, name: &str, tracks: &[Track]) -> String {
        let name = name.trim();
        let name = if name.is_empty() { crate::tr!("dialog-my-playlist").to_owned() } else { name.to_owned() };
        let mut id = format!("{}", super::wrapped::unix_now());
        while self.local_playlists.list.iter().any(|p| p.id == id) {
            id.push('0');
        }
        self.local_playlists.list.push(LocalPlaylist {
            id: id.clone(),
            name,
            tracks: tracks.to_vec(),
        });
        self.local_playlists.save();
        self.toast(crate::tr!("local-created"));
        id
    }

    /// Adds songs to a local playlist, skipping ones already there. Returns how many were new.
    pub(super) fn local_add(&mut self, id: &str, tracks: &[Track]) -> usize {
        let Some(pl) = self.local_playlists.list.iter_mut().find(|p| p.id == id) else { return 0 };
        let mut added = 0;
        for t in tracks {
            if !pl.tracks.iter().any(|x| x.id == t.id) {
                pl.tracks.push(t.clone());
                added += 1;
            }
        }
        if added > 0 {
            self.local_playlists.save();
        }
        added
    }

    pub(super) fn local_remove(&mut self, id: &str, track: &Track) {
        if let Some(pl) = self.local_playlists.list.iter_mut().find(|p| p.id == id) {
            pl.tracks.retain(|t| t.id != track.id);
            self.local_playlists.save();
        }
    }

    pub(super) fn local_delete(&mut self, id: &str) {
        self.local_playlists.list.retain(|p| p.id != id);
        if self.local_selected.as_deref() == Some(id) {
            self.local_selected = None;
        }
        self.local_playlists.save();
        self.toast(crate::tr!("local-deleted"));
    }
}

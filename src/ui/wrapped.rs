//! Wrapped: listening stats recorded on this device (no account needed), plus a
//! full backup (settings + Wrapped history) in one JSON file.
//!
//! Plays are recorded from the queue's current song and the play generation:
//! when either changes, the song that just ended is written down with how long
//! it actually played (wall-clock, capped at its duration).

use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{Align, FontId, Frame, Layout, RichText, Ui, Vec2};

use super::App;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PlayEvent {
    pub ts: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub listened: u32,
    pub completed: bool,
}

struct Current {
    generation: u64,
    id: String,
    title: String,
    artist: String,
    album: String,
    duration: u32,
    started: i64,
}

pub struct Recorder {
    events: Vec<PlayEvent>,
    current: Option<Current>,
}

const MAX_EVENTS: usize = 20_000;

fn storage_path() -> PathBuf {
    crate::data_dir().join("wrapped.json")
}

pub(super) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Recorder {
    pub fn load() -> Self {
        let events = std::fs::read_to_string(storage_path())
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<PlayEvent>>(&text).ok())
            .unwrap_or_default();
        Self { events, current: None }
    }

    fn save(&self) {
        let path = storage_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string(&self.events) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    fn finish(&mut self, now: i64) {
        let Some(cur) = self.current.take() else { return };
        let elapsed = (now - cur.started).max(0) as u32;
        let listened = if cur.duration > 0 { elapsed.min(cur.duration) } else { elapsed };
        if listened < 5 {
            return;
        }
        let completed = cur.duration > 0 && listened * 5 >= cur.duration * 4;
        self.events.push(PlayEvent {
            ts: cur.started,
            title: cur.title,
            artist: cur.artist,
            album: cur.album,
            listened,
            completed,
        });
        if self.events.len() > MAX_EVENTS {
            let excess = self.events.len() - MAX_EVENTS;
            self.events.drain(0..excess);
        }
        self.save();
    }

    fn clear(&mut self) {
        self.events.clear();
        self.current = None;
        self.save();
    }
}

impl App {
    /// Records the song that just ended whenever the play changes.
    pub(super) fn wrapped_tick(&mut self) {
        let generation = self.generation;
        let snapshot = self.queue.current().map(|t| {
            (
                t.id.clone(),
                t.title.clone(),
                t.artists.iter().map(|a| a.name.clone()).collect::<Vec<_>>().join(", "),
                t.album.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
                t.duration.unwrap_or(0),
            )
        });
        let changed = match (&self.wrapped.current, &snapshot) {
            (Some(cur), Some((id, ..))) => cur.generation != generation || cur.id != *id,
            (None, Some(_)) => true,
            (Some(_), None) => true,
            _ => false,
        };
        if !changed {
            return;
        }
        let now = unix_now();
        self.wrapped.finish(now);
        if let Some((id, title, artist, album, duration)) = snapshot {
            self.wrapped.current = Some(Current {
                generation,
                id,
                title,
                artist,
                album,
                duration,
                started: now,
            });
        }
    }
}

#[derive(Default)]
struct Summary {
    total_secs: u64,
    plays: usize,
    completed: usize,
    top_tracks: Vec<((String, String), u64, u64)>,
    top_artists: Vec<(String, u64, u64)>,
    by_hour: [u64; 24],
}

fn summarize(events: &[PlayEvent]) -> Summary {
    let mut by_track: BTreeMap<(String, String), (u64, u64)> = BTreeMap::new();
    let mut by_artist: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut sum = Summary::default();
    for e in events {
        sum.total_secs += e.listened as u64;
        sum.plays += 1;
        if e.completed {
            sum.completed += 1;
        }
        let t = by_track.entry((e.title.clone(), e.artist.clone())).or_insert((0, 0));
        t.0 += 1;
        t.1 += e.listened as u64;
        let a = by_artist.entry(e.artist.clone()).or_insert((0, 0));
        a.0 += 1;
        a.1 += e.listened as u64;
        let hour = ((e.ts.div_euclid(3600)) % 24).rem_euclid(24) as usize;
        sum.by_hour[hour] += e.listened as u64;
    }
    sum.top_tracks = by_track.into_iter().map(|(k, (plays, secs))| (k, plays, secs)).collect();
    sum.top_tracks.sort_by(|a, b| b.2.cmp(&a.2).then(b.1.cmp(&a.1)));
    sum.top_tracks.truncate(8);
    sum.top_artists = by_artist.into_iter().map(|(k, (plays, secs))| (k, plays, secs)).collect();
    sum.top_artists.sort_by(|a, b| b.2.cmp(&a.2).then(b.1.cmp(&a.1)));
    sum.top_artists.truncate(5);
    sum
}

pub(super) fn page(app: &mut App, ui: &mut Ui) {
    let on = crate::theme::text();
    let dim = crate::theme::text_dim();
    ui.label(RichText::new(crate::tr!("wrapped-title")).color(on).size(26.0).strong());
    ui.label(RichText::new(crate::tr!("wrapped-sub")).color(dim).size(13.0));
    ui.add_space(10.0);

    if app.wrapped.events.is_empty() {
        ui.label(RichText::new(crate::tr!("wrapped-empty")).color(dim).size(14.0));
        return;
    }
    let sum = summarize(&app.wrapped.events);
    let hours = sum.total_secs / 3600;
    let mins = (sum.total_secs % 3600) / 60;

    ui.horizontal_wrapped(|ui| {
        for (value, label) in [
            (format!("{}h {}m", hours, mins), crate::tr!("wrapped-total-time")),
            (format!("{}", sum.plays), crate::tr!("wrapped-plays")),
            (format!("{}", sum.completed), crate::tr!("wrapped-finished")),
            (format!("{}", sum.plays - sum.completed), crate::tr!("wrapped-skipped")),
        ] {
            Frame::default()
                .fill(crate::theme::glass(0.08))
                .corner_radius(egui::CornerRadius::same(12))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(120.0);
                        ui.label(RichText::new(value).color(on).size(22.0).strong());
                        ui.label(RichText::new(label).color(dim).size(12.0));
                    });
                });
            ui.add_space(6.0);
        }
    });
    ui.add_space(16.0);

    ui.label(RichText::new(crate::tr!("wrapped-top-tracks")).color(on).size(19.0).strong());
    ui.add_space(4.0);
    for (rank, ((title, artist), plays, secs)) in sum.top_tracks.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{}.", rank + 1)).color(dim).size(14.0));
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(title.clone()).color(on).size(15.0).strong());
                ui.label(RichText::new(artist.clone()).color(dim).size(12.5));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("{} · {}", plays, super::fmt_time((*secs).min(u32::MAX as u64) as u32))).color(dim).size(13.0));
            });
        });
        ui.add_space(5.0);
    }
    ui.add_space(12.0);

    ui.label(RichText::new(crate::tr!("wrapped-top-artists")).color(on).size(19.0).strong());
    ui.add_space(4.0);
    for (artist, plays, secs) in &sum.top_artists {
        ui.horizontal(|ui| {
            ui.label(RichText::new(artist.clone()).color(on).size(15.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("{} · {}", plays, super::fmt_time((*secs).min(u32::MAX as u64) as u32))).color(dim).size(13.0));
            });
        });
        ui.add_space(5.0);
    }
    ui.add_space(12.0);

    ui.label(RichText::new(crate::tr!("wrapped-by-hour")).color(on).size(19.0).strong());
    ui.add_space(6.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width().min(720.0), 120.0), egui::Sense::hover());
    let accent = ui.style().visuals.hyperlink_color;
    let max_h = sum.by_hour.iter().max().copied().unwrap_or(1).max(1);
    let bw = rect.width() / 24.0;
    for (h, secs) in sum.by_hour.iter().enumerate() {
        let frac = *secs as f32 / max_h as f32;
        let bh = (frac * (rect.height() - 20.0)).max(2.0);
        let x = rect.left() + h as f32 * bw;
        let bar = egui::Rect::from_min_max(
            egui::pos2(x + 2.0, rect.bottom() - 18.0 - bh),
            egui::pos2(x + bw - 2.0, rect.bottom() - 18.0),
        );
        ui.painter().rect_filled(bar, 3.0, accent);
        if h % 3 == 0 {
            ui.painter().text(
                egui::pos2(x + bw / 2.0, rect.bottom() - 5.0),
                egui::Align2::CENTER_CENTER,
                format!("{}", h),
                FontId::proportional(10.0),
                dim,
            );
        }
    }
    ui.add_space(14.0);

    let top_track = sum.top_tracks.first()
        .map(|((t, a), _, _)| format!("{} — {}", t, a))
        .unwrap_or_default();
    let top_artist = sum.top_artists.first().map(|(a, _, _)| a.clone()).unwrap_or_default();
    let share = crate::tr!("wrapped-share-text", hours = hours.to_string(), mins = mins.to_string(), plays = sum.plays.to_string(), track = top_track.as_str(), artist = top_artist.as_str());
    ui.horizontal(|ui| {
        if super::widgets::pill(ui, crate::tr!("wrapped-share"), Some(crate::theme::icon::COPY), false).clicked() {
            ui.ctx().copy_text(share.clone());
            app.toast(crate::tr!("wrapped-copied"));
        }
        if super::widgets::pill(ui, crate::tr!("wrapped-clear"), Some(crate::theme::icon::X), false).clicked() {
            app.wrapped.clear();
            app.toast(crate::tr!("wrapped-cleared"));
        }
    });
}

// ---------------- Full backup (settings + Wrapped history) ----------------

#[derive(serde::Serialize, serde::Deserialize)]
struct BackupFile {
    app: String,
    version: u32,
    settings: BTreeMap<String, String>,
    #[serde(default)]
    wrapped: Vec<PlayEvent>,
}

pub enum BackupPicked {
    Export(PathBuf),
    /// The file's text, read on the picker's thread (capped), or why it couldn't be read.
    Import(Result<String, String>),
}

const BACKUP_APP: &str = "ytm-rs backup";
const BACKUP_VERSION: u32 = 1;
const BACKUP_MAX_BYTES: u64 = 16 << 20;

impl App {
    pub(super) fn pick_backup_export(&self, ctx: &egui::Context) {
        let slot = self.backup_file.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new()
                .set_title(crate::tr!("backup-export"))
                .set_file_name("ytm-rs backup.json")
                .add_filter("JSON", &["json"]);
            if let Some(path) = super::picking(|| dialog.save_file()) {
                *slot.lock().unwrap() = Some(BackupPicked::Export(path));
                ctx2.request_repaint();
            }
        });
    }

    pub(super) fn pick_backup_import(&self, ctx: &egui::Context) {
        let slot = self.backup_file.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new()
                .set_title(crate::tr!("backup-import"))
                .add_filter("JSON", &["json"]);
            if let Some(path) = super::picking(|| dialog.pick_file()) {
                let result = (|| -> Result<String, String> {
                    use std::io::Read;
                    let mut text = String::new();
                    std::fs::File::open(&path)
                        .and_then(|f| f.take(BACKUP_MAX_BYTES + 1).read_to_string(&mut text))
                        .map_err(|_| crate::tr!("backup-unreadable").to_owned())?;
                    if text.len() as u64 > BACKUP_MAX_BYTES {
                        return Err(crate::tr!("backup-unreadable").to_owned());
                    }
                    Ok(text)
                })();
                *slot.lock().unwrap() = Some(BackupPicked::Import(result));
                ctx2.request_repaint();
            }
        });
    }

    pub(super) fn backup_picked(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let Some(picked) = self.backup_file.lock().unwrap().take() else { return };
        match picked {
            BackupPicked::Export(path) => {
                let Some(storage) = frame.storage_mut() else { return };
                eframe::App::save(self, storage);
                let text = super::settings_file::export(|k| storage.get_string(k));
                let settings: BTreeMap<String, String> = serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .and_then(|v| v.get("settings").cloned())
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let backup = BackupFile {
                    app: BACKUP_APP.to_owned(),
                    version: BACKUP_VERSION,
                    settings,
                    wrapped: self.wrapped.events.clone(),
                };
                match serde_json::to_string_pretty(&backup).map(|t| std::fs::write(&path, t)) {
                    Ok(Ok(())) => self.toast(crate::tr!("backup-exported")),
                    Ok(Err(e)) => self.toast(crate::tr!("backup-failed", error = e.to_string())),
                    Err(e) => self.toast(crate::tr!("backup-failed", error = e.to_string())),
                }
            }
            BackupPicked::Import(Err(e)) => self.toast(e),
            BackupPicked::Import(Ok(text)) => {
                let backup: BackupFile = match serde_json::from_str::<BackupFile>(text.trim_start_matches('\u{feff}')) {
                    Ok(b) if b.app == BACKUP_APP => b,
                    _ => {
                        self.toast(crate::tr!("backup-not-backup"));
                        return;
                    }
                };
                if backup.version > BACKUP_VERSION {
                    self.toast(crate::tr!("backup-newer"));
                    return;
                }
                // Validate settings through the settings-file parser, then apply like an import.
                let settings_text = serde_json::json!({
                    "app": "ytm-rs settings",
                    "version": 1,
                    "settings": backup.settings,
                })
                .to_string();
                let settings = match super::settings_file::parse(&settings_text) {
                    Ok(s) => s,
                    Err(_) => {
                        self.toast(crate::tr!("backup-not-backup"));
                        return;
                    }
                };
                let Some(storage) = frame.storage_mut() else { return };
                for (k, v) in &settings {
                    storage.set_string(k, v.clone());
                }
                storage.flush();
                self.imported = Some(settings);
                self.wrapped.events = backup.wrapped.into_iter().take(MAX_EVENTS).collect();
                self.wrapped.save();
                self.toast(crate::tr!("backup-imported"));
                self.restart(ctx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(ts: i64, title: &str, artist: &str, listened: u32) -> PlayEvent {
        PlayEvent {
            ts,
            title: title.to_owned(),
            artist: artist.to_owned(),
            album: String::new(),
            listened,
            completed: listened >= 100,
        }
    }

    #[test]
    fn summary_counts_and_ranks() {
        let events = vec![
            ev(0, "A", "X", 200),
            ev(3600, "A", "X", 180),
            ev(7200, "B", "Y", 60),
            ev(13 * 3600, "C", "X", 30),
        ];
        let s = summarize(&events);
        assert_eq!(s.plays, 4);
        assert_eq!(s.total_secs, 470);
        assert_eq!(s.top_tracks[0].0, ("A".to_string(), "X".to_string()));
        assert_eq!(s.top_tracks[0].1, 2);
        assert_eq!(s.top_artists[0].0, "X");
        assert_eq!(s.by_hour[13], 30);
    }
}

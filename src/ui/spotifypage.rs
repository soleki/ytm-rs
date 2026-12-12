//! The Spotify page (sidebar › Spotify), modeled on Spotifast (MIT, crmne/spotifast):
//! browse and search Spotify natively, in this app, with no browser engine. Reading
//! uses the transfer's Web API client (a free Spotify sign-in is enough); songs play
//! matched on YouTube Music through the app's own engine, since Spotify's audio needs
//! Premium. A playlist can also be copied to YouTube Music, or saved as a local one.

use egui::{Color32, Rect, RichText, Sense, Ui, pos2, vec2};

use super::pages::settings_card;
use super::transfer::{badge, source_row, spotify_thumbs};
use super::widgets::{icon_at, loader, paint_cover, pill, text_at};
use super::{Action, App, Page};
use crate::model::Track as YtTrack;
use crate::theme::{self, icon};
use crate::transfer::spotify::{Source, Track as SpTrack};
use crate::transfer::{Account, Dest};

/// The Spotify page's own state: the playlist being read, and a play/save waiting on
/// its songs being matched on YouTube Music.
#[derive(Default)]
pub struct State {
    pub open: Option<Source>,
    pub resolve_key: Option<String>,
    pub play_at: Option<usize>,
    pub shuffle: bool,
    pub save_local: bool,
    pub save_name: String,
}

impl State {
    fn busy(&self) -> bool {
        self.resolve_key.is_some() && (self.play_at.is_some() || self.shuffle || self.save_local)
    }

    fn clear_pending(&mut self) {
        self.resolve_key = None;
        self.play_at = None;
        self.shuffle = false;
        self.save_local = false;
    }
}

fn dim(ui: &mut Ui, text: impl AsRef<str>) {
    ui.label(RichText::new(text.as_ref()).font(theme::regular(13.0)).color(theme::text_dim()));
}

fn secs(s: u32) -> String {
    format!("{}:{:02}", s / 60, s % 60)
}

pub fn page(app: &mut App, ui: &mut Ui) {
    let xfer = app.transfer.clone();
    xfer.ensure_account(&app.backend);
    finish_resolve(app);
    let accent = app.accent_color();
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
        badge(ui, r);
        ui.add_space(6.0);
        ui.label(RichText::new(crate::tr!("nav-spotify")).font(theme::bold(30.0)).color(theme::text()));
    });
    ui.add_space(4.0);
    dim(ui, crate::tr!("spotify-intro"));
    ui.add_space(18.0);
    if let Some(source) = app.spotify.open.clone() {
        playlist_page(app, ui, source, accent);
        return;
    }
    let account = xfer.account.lock().unwrap().clone();
    search_card(app, ui, &account, accent);
    match &account {
        Account::SignedIn { library, .. } => {
            ui.add_space(18.0);
            settings_card(ui, |ui| {
                ui.add_space(14.0);
                ui.label(RichText::new(crate::tr!("spotify-your-library").to_uppercase()).font(theme::bold(11.5)).color(theme::text_faint()));
                ui.add_space(10.0);
                if library.is_empty() {
                    dim(ui, crate::tr!("transfer-empty-library"));
                }
                for e in library {
                    if source_row(ui, e, false, false, accent) {
                        app.spotify.open = Some(e.source.clone());
                        xfer.open_spotify_playlist(&app.backend, &e.source);
                    }
                    ui.add_space(6.0);
                }
                ui.add_space(8.0);
            });
        }
        Account::Unknown | Account::Loading => {
            ui.add_space(18.0);
            settings_card(ui, |ui| {
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    loader(ui);
                    dim(ui, crate::tr!("transfer-loading-library"));
                });
                ui.add_space(14.0);
            });
        }
        Account::SignedOut | Account::Failed(_) => {}
    }
}

fn search_card(app: &mut App, ui: &mut Ui, account: &Account, accent: Color32) {
    let xfer = app.transfer.clone();
    settings_card(ui, |ui| {
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut app.xfer.search_query)
                    .hint_text(crate::tr!("transfer-search-hint"))
                    .font(theme::regular(14.0))
                    .desired_width((ui.available_width() * 0.72).max(160.0)),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if pill(ui, crate::tr!("transfer-search-button"), None, false).clicked() || enter {
                let q = app.xfer.search_query.trim().to_owned();
                if !q.is_empty() {
                    app.xfer.search_for = q.clone();
                    xfer.search_spotify(&app.backend, &q);
                    xfer.search_spotify_tracks(&app.backend, &q);
                }
            }
        });
        ui.add_space(8.0);
        match account {
            Account::SignedIn { name, .. } => {
                dim(ui, crate::tr!("transfer-signed-in-as", name = name.as_str()));
            }
            Account::Failed(e) => {
                ui.label(RichText::new(e).font(theme::regular(13.0)).color(theme::RED));
            }
            _ => {
                ui.horizontal(|ui| {
                    dim(ui, crate::tr!("transfer-search-sign-in-hint"));
                    ui.add_space(10.0);
                    if pill(ui, crate::tr!("transfer-sign-in-spotify"), None, true).clicked() {
                        app.start_spotify_sign_in(ui.ctx());
                    }
                });
            }
        }
        // Playlist hits, picked like the Transfer page's.
        let playlists = xfer.search.lock().unwrap().clone().filter(|(q, _)| *q == app.xfer.search_for);
        match &playlists {
            Some((_, None)) => {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    loader(ui);
                    dim(ui, crate::tr!("transfer-searching"));
                });
            }
            Some((_, Some(Err(e)))) => {
                ui.add_space(8.0);
                ui.label(RichText::new(e).font(theme::regular(13.0)).color(theme::RED));
            }
            Some((_, Some(Ok(hits)))) if hits.is_empty() => {}
            Some((_, Some(Ok(hits)))) => {
                ui.add_space(10.0);
                ui.label(RichText::new(crate::tr!("nav-playlists").to_uppercase()).font(theme::bold(11.5)).color(theme::text_faint()));
                ui.add_space(8.0);
                for e in hits {
                    if source_row(ui, e, false, false, accent) {
                        app.spotify.open = Some(e.source.clone());
                        xfer.open_spotify_playlist(&app.backend, &e.source);
                    }
                    ui.add_space(6.0);
                }
            }
            None => {}
        }
        // Song hits: click one to play it (matched on YouTube Music).
        let songs = xfer.track_search.lock().unwrap().clone().filter(|(q, _)| *q == app.xfer.search_for);
        match &songs {
            Some((_, Some(Ok(hits)))) if !hits.is_empty() => {
                ui.add_space(10.0);
                ui.label(RichText::new(crate::tr!("nav-songs").to_uppercase()).font(theme::bold(11.5)).color(theme::text_faint()));
                ui.add_space(8.0);
                for t in hits {
                    if track_row(ui, t) {
                        let key = format!("track:{}", t.uri.as_deref().unwrap_or(""));
                        app.spotify.resolve_key = Some(key.clone());
                        app.spotify.play_at = Some(0);
                        app.spotify.shuffle = false;
                        app.spotify.save_local = false;
                        xfer.resolve_spotify(&app.backend, &key, std::slice::from_ref(t));
                    }
                    ui.add_space(4.0);
                }
            }
            Some((_, Some(Ok(_)))) => {
                ui.add_space(8.0);
                dim(ui, crate::tr!("transfer-no-results"));
            }
            _ => {}
        }
        if app.spotify.busy() {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                loader(ui);
                dim(ui, crate::tr!("spotify-finding"));
            });
        }
        ui.add_space(14.0);
    });
}

fn playlist_page(app: &mut App, ui: &mut Ui, source: Source, _accent: Color32) {
    let xfer = app.transfer.clone();
    xfer.open_spotify_playlist(&app.backend, &source);
    if pill(ui, crate::tr!("nav-back"), Some(icon::CHEVRON_LEFT), false).clicked() {
        app.spotify.open = None;
        app.spotify.clear_pending();
        return;
    }
    ui.add_space(14.0);
    let key = source.key().to_owned();
    let slot = xfer.spotify_playlist.lock().unwrap().clone().filter(|(k, _)| *k == key);
    match slot {
        Some((_, Some(Ok(pl)))) => {
            ui.horizontal_top(|ui| {
                if source == Source::Liked {
                    let (rect, _) = ui.allocate_exact_size(vec2(120.0, 120.0), Sense::hover());
                    ui.painter().rect_filled(rect, theme::corner(10.0), Color32::from_rgb(80, 56, 200));
                    super::widgets::heart(ui, rect.center(), 52.0, 1.0, Color32::WHITE, Color32::WHITE);
                } else {
                    let (rect, _) = ui.allocate_exact_size(vec2(120.0, 120.0), Sense::hover());
                    paint_cover(ui, rect, &spotify_thumbs(&pl.art), 10.0, 1.0);
                }
                ui.add_space(16.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(&pl.name).font(theme::bold(28.0)).color(theme::text()));
                    ui.add_space(6.0);
                    let mut meta = format!("{} · {}", pl.tracks.len(), crate::tr!("nav-songs"));
                    if pl.skipped > 0 {
                        meta.push_str(&format!(" · {}", crate::tr!("spotify-skipped", count = pl.skipped)));
                    }
                    dim(ui, &meta);
                });
            });
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if pill(ui, crate::tr!("ui-play"), Some(icon::PLAY), true).clicked() {
                    play(app, &key, &pl.tracks, 0, false);
                }
                ui.add_space(8.0);
                if pill(ui, crate::tr!("ui-shuffle"), Some(icon::SHUFFLE), false).clicked() {
                    play(app, &key, &pl.tracks, 0, true);
                }
                ui.add_space(8.0);
                if app.logged_in && pill(ui, crate::tr!("spotify-copy-to-youtube"), Some(icon::UPLOAD), false).clicked() {
                    let dest = match &source {
                        Source::Liked => Dest::Liked,
                        Source::Playlist(_) => Dest::Playlist(pl.name.clone()),
                    };
                    xfer.start(&app.backend, source.clone(), dest, false, false);
                    app.go(Page::Transfer);
                }
                ui.add_space(8.0);
                if pill(ui, crate::tr!("spotify-save-local"), Some(icon::LIST_PLUS), false).clicked() {
                    app.spotify.resolve_key = Some(key.clone());
                    app.spotify.save_local = true;
                    app.spotify.save_name = pl.name.clone();
                    app.spotify.play_at = None;
                    app.spotify.shuffle = false;
                    xfer.resolve_spotify(&app.backend, &key, &pl.tracks);
                }
            });
            if !app.logged_in {
                ui.add_space(8.0);
                dim(ui, crate::tr!("spotify-needs-youtube"));
            }
            if app.spotify.busy() && app.spotify.resolve_key.as_deref() == Some(key.as_str()) {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    loader(ui);
                    dim(ui, crate::tr!("spotify-finding"));
                });
            }
            ui.add_space(12.0);
            for (i, t) in pl.tracks.iter().enumerate() {
                if track_row(ui, t) {
                    play(app, &key, &pl.tracks, i, false);
                }
                ui.add_space(4.0);
            }
        }
        Some((_, Some(Err(e)))) => {
            ui.label(RichText::new(e).font(theme::regular(13.0)).color(theme::RED));
        }
        _ => {
            ui.horizontal(|ui| {
                loader(ui);
                dim(ui, crate::tr!("spotify-loading-playlist"));
            });
        }
    }
}

/// Ask for `tracks` matched on YouTube Music, then play them from `at` (or shuffled).
fn play(app: &mut App, key: &str, tracks: &[SpTrack], at: usize, shuffle: bool) {
    app.spotify.resolve_key = Some(key.to_owned());
    app.spotify.play_at = Some(at);
    app.spotify.shuffle = shuffle;
    app.spotify.save_local = false;
    app.transfer.resolve_spotify(&app.backend, key, tracks);
}

/// A finished match becomes the play (or the local playlist) it was asked for, once.
fn finish_resolve(app: &mut App) {
    let Some(key) = app.spotify.resolve_key.clone() else { return };
    if !app.spotify.busy() {
        return;
    }
    let slot = app.transfer.resolved.lock().unwrap().clone();
    let Some((_, Some(Ok(list)))) = slot.filter(|(k, _)| *k == key) else { return };
    let play_at = app.spotify.play_at.take();
    let shuffle = app.spotify.shuffle;
    let save = app.spotify.save_local;
    let name = std::mem::take(&mut app.spotify.save_name);
    app.spotify.clear_pending();
    let queue: Vec<YtTrack> = list.iter().filter_map(|o| o.clone()).collect();
    if queue.is_empty() {
        app.toast(crate::tr!("spotify-none-found"));
        return;
    }
    if save {
        let _ = app.local_create(&name, &queue);
    }
    if shuffle {
        app.actions.push(Action::Shuffle(queue));
    } else if let Some(at) = play_at {
        let idx = list[..at.min(list.len())].iter().filter(|o| o.is_some()).count().min(queue.len() - 1);
        app.actions.push(Action::Play(queue, idx));
    }
}

/// One Spotify song row: cover, title, artists, length. Clicking plays it.
fn track_row(ui: &mut Ui, t: &SpTrack) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    ui.painter().rect_filled(rect, theme::corner(10.0), theme::glass(0.04 * h));
    let img = Rect::from_min_size(pos2(rect.left() + 8.0, rect.center().y - 20.0), vec2(40.0, 40.0));
    match &t.art {
        Some(_) => paint_cover(ui, img, &spotify_thumbs(&t.art), 6.0, 1.0),
        None => {
            ui.painter().rect_filled(img, theme::corner(6.0), theme::glass(0.08));
            icon_at(ui, img.center(), icon::MUSIC, 18.0, theme::text_dim());
        }
    }
    let x = img.right() + 12.0;
    let tw = rect.right() - x - 64.0;
    text_at(ui, pos2(x, rect.center().y - 11.0), &t.name, theme::semibold(14.5), theme::text(), tw);
    let mut artist = t.artist_line();
    if t.local {
        artist.push_str(&format!(" · {}", crate::tr!("spotify-local-file")));
    }
    text_at(ui, pos2(x, rect.center().y + 9.0), &artist, theme::regular(13.0), theme::text_dim(), tw);
    if let Some(d) = t.duration {
        text_at(ui, pos2(rect.right() - 56.0, rect.center().y), &secs(d), theme::regular(13.0), theme::text_dim(), 48.0);
    }
    resp.clicked()
}

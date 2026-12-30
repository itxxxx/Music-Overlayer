//! Every setting, as the lower part of the big view: panels of rows, in two columns where there's
//! room, and a search over them. The rows come from one list (`groups`), which the heights, the
//! drawing and the search all read; what a row does goes the same way as in the right-click menu.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};

use eframe::egui::{self, Align, Color32, Galley, Id, Painter, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use super::fonts::Weight;
use super::menu::{self, Typed, Typing};
use super::paint::{self, Fx, Icon, Style, black, white};
use super::{App, Lyr, anim, lyrics_view, pick, place};
use crate::background::{self, Status};
use crate::profile;
use crate::model::{EqSettings, Folded, LogoColor, LogoFinish, LogoMotion, LogoStyle, LyricsSize, LyricsStatus, Player, Settings, Skin, TrayAction, VisualizerStyle};

/// Narrower than this, there's one column.
const TWO_COLUMNS: f32 = 700.0;
const GAP: f32 = 12.0;
/// The title and the search field.
const HEAD_H: f32 = 44.0;
const SEARCH_W: f32 = 260.0;
const SEARCH_MOST: usize = 40;
const PAD: f32 = 14.0;
const TITLE_H: f32 = 36.0;
const PANEL_BOTTOM: f32 = 8.0;
const RADIUS: f32 = 18.0;
/// Above and below what's in a row.
const ROW_PAD: f32 = 6.0;
/// The least a row's text takes.
const ROW_LEAST: f32 = 20.0;
/// Between a text and the control under it, and beside it.
const UNDER: f32 = 8.0;
const BESIDE: f32 = 14.0;
const CHIP_H: f32 = 24.0;
const CHIP_GAP: f32 = 5.0;
const CHIP_PAD: f32 = 10.0;
const SLIDER_MOST: f32 = 230.0;
const SLIDER_VALUE: f32 = 46.0;
const THUMB: f32 = 6.0;
const STEPPER_W: f32 = 150.0;
const SKIN_H: f32 = 64.0;
const LOGO_TILE_H: f32 = 54.0;
const LOGO_PREVIEW_W: f32 = 94.0;
const TILE_GAP: f32 = 6.0;
const PREVIEW_H: f32 = 92.0;
const FIELD_H: f32 = 30.0;
const BUTTON_H: f32 = 28.0;
/// How long "Reset all" waits for the second click, in seconds.
const CONFIRM: f64 = 4.0;

const LABEL: Style = Style::new(12.5, Weight::Semibold, 16.0);
const HINT: Style = Style::new(11.0, Weight::Medium, 14.0);
const CHIP: Style = Style::new(11.5, Weight::Bold, 15.0);
const TILE: Style = Style::new(10.5, Weight::Bold, 14.0);

const RED: Color32 = Color32::from_rgb(190, 58, 66);
const PINK: Color32 = Color32::from_rgb(255, 160, 150);

/// A picture that can be set from a link, a path or the file dialog.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Picture {
    Background,
    Logo,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Field {
    Search,
    Picture(Picture),
}

#[derive(Default)]
pub struct State {
    search: String,
    /// The field being typed in, and whether it was drawn in this frame.
    typing: Option<(Field, Typing)>,
    typing_drawn: bool,
    /// The slider being dragged, and where it is.
    held: Option<(String, f32)>,
    /// "Reset all" was clicked: until when a second click does it.
    confirm: Option<f64>,
}

impl State {
    /// The demo's: the settings searched for, if asked for.
    pub(super) fn demo_search(&mut self) {
        if let Ok(search) = std::env::var("MUSIC_OVERLAYER_DEMO_SEARCH") {
            self.search = search;
        }
    }
}

/// Sending and getting profiles: the dialog while it's open, what came of the last try, and the
/// settings from before a profile was used.
#[derive(Default)]
pub struct Sharing {
    job: Option<Receiver<pick::Shared>>,
    note: Option<String>,
    undo: Option<Settings>,
}

/// What a click on a row does.
enum Do {
    Act(TrayAction),
    Set(Box<dyn Fn(&mut Settings)>),
    Fold(Folded),
    CardSize(f32),
    /// Moves this song's lyrics, in ms.
    Nudge(f64),
    Paste(Picture),
    Choose(Picture),
    Remove(Picture),
    ResetAll,
    CopyCode,
    PasteCode,
    /// Opens the page of the newer version.
    GetUpdate(String),
    SaveProfile,
    OpenProfile,
    UndoProfile,
}

struct Slider {
    value: f32,
    from: f32,
    to: f32,
    step: f32,
    /// A double click goes back to it.
    usual: f32,
    /// Used while it's dragged; otherwise only once it's let go.
    live: bool,
    text: fn(f32) -> String,
    set: Box<dyn Fn(f32) -> Do>,
}

/// How a button or a choice looks.
#[derive(Clone, Copy, PartialEq)]
enum Chip {
    Plain,
    Picked,
    /// Red under the mouse.
    Risky,
    /// Red.
    Danger,
    Dead,
}

enum Kind {
    Switch(bool, Do),
    /// The choices and what picking each does, and the one picked.
    Choice(Vec<(&'static str, Do)>, usize),
    Slider(Slider),
    /// A value between two arrows; clicking it does the last one, if there is one.
    Stepper(String, Do, Do, Option<Do>),
    Button(&'static str, Chip, Do),
    Buttons(Vec<(&'static str, Chip, Do)>),
    Skins(Skin),
    /// The one picked, and its size.
    Logos(LogoStyle, f32),
    /// The background as it looks now.
    Preview,
    /// A link or path, and what went wrong with it.
    Source(Picture, String, Option<String>),
    Usage,
    Text,
}

impl Kind {
    /// What its part `index` does.
    fn action(self, index: usize) -> Option<Do> {
        match self {
            Kind::Switch(_, what) | Kind::Button(_, _, what) => Some(what),
            Kind::Choice(parts, _) => parts.into_iter().nth(index).map(|part| part.1),
            Kind::Buttons(parts) => parts.into_iter().nth(index).map(|part| part.2),
            Kind::Stepper(_, less, more, back) => [Some(less), Some(more), back].into_iter().nth(index).flatten(),
            _ => None,
        }
    }
}

struct Row {
    label: String,
    hint: String,
    kind: Kind,
    /// Otherwise it's drawn faded and can't be clicked: it would change nothing right now.
    on: bool,
    /// More to find it by.
    words: &'static str,
    /// Tells it from the others in its group (two players can have the same name).
    key: String,
    /// The fields of `Settings` it's for.
    #[cfg_attr(not(test), allow(dead_code))]
    fields: &'static [&'static str],
}

impl Row {
    fn new(label: &str, hint: &str, kind: Kind, fields: &'static [&'static str]) -> Row {
        Row { label: label.into(), hint: hint.into(), kind, on: true, words: "", key: label.into(), fields }
    }

    fn words(mut self, words: &'static str) -> Row {
        self.words = words;
        self
    }

    fn key(mut self, key: &str) -> Row {
        self.key = key.into();
        self
    }

    fn when(mut self, on: bool) -> Row {
        self.on = on;
        self
    }

    fn matches(&self, title: &str, query: &str) -> bool {
        let choices: Vec<&str> = match &self.kind {
            Kind::Choice(parts, _) => parts.iter().map(|part| part.0).collect(),
            Kind::Buttons(parts) => parts.iter().map(|part| part.0).collect(),
            Kind::Skins(_) => Skin::ALL.iter().map(|skin| skin.label()).collect(),
            Kind::Logos(..) => LogoStyle::ALL.iter().map(|logo| logo.label()).collect(),
            _ => Vec::new(),
        };
        let text = format!("{title} {} {} {} {}", self.label, self.hint, self.words, choices.join(" ")).to_lowercase();
        query.to_lowercase().split_whitespace().all(|word| text.contains(word))
    }
}

struct Group {
    title: &'static str,
    /// In the right column, when there are two.
    right: bool,
    rows: Vec<Row>,
}

fn set(change: impl Fn(&mut Settings) + 'static) -> Do {
    Do::Set(Box::new(change))
}

/// A switch for a field of the settings.
fn switch(on: bool, field: fn(&mut Settings) -> &mut bool) -> Kind {
    Kind::Switch(on, set(move |s| *field(s) = !on))
}

fn choice<T: Copy + PartialEq>(all: &[T], now: T, label: impl Fn(T) -> &'static str, pick: impl Fn(T) -> Do) -> Kind {
    let at = all.iter().position(|&one| one == now).unwrap_or(0);
    Kind::Choice(all.iter().map(|&one| (label(one), pick(one))).collect(), at)
}

/// A slider that's used while it's dragged.
fn slider(value: f32, (from, to, step): (f32, f32, f32), usual: f32, text: fn(f32) -> String, set: impl Fn(f32) -> Do + 'static) -> Slider {
    Slider { value, from, to, step, usual, live: true, text, set: Box::new(set) }
}

/// One that's used once it's let go: remaking a picture or the window at every step would be
/// too much.
fn once_let_go(slider: Slider) -> Kind {
    Kind::Slider(Slider { live: false, ..slider })
}

fn percent(value: f32) -> String {
    format!("{:.0}%", value * 100.0)
}

/// What the rows show.
struct Facts<'a> {
    settings: &'a Settings,
    seen: &'a [Player],
    background: Status,
    /// How far this song's lyrics are moved; None without synced lyrics.
    offset: Option<f64>,
    /// "Reset all" was clicked once.
    confirm: bool,
    /// What came of sending or getting a profile, and whether that can be undone.
    shared: (Option<&'a str>, bool),
    /// A newer version that's out.
    newer: Option<&'a crate::update::Newer>,
}

/// Every row there is.
fn groups(facts: &Facts) -> Vec<Group> {
    let group = |title, right, rows| Group { title, right, rows };
    vec![
        group("Style", false, style_rows(facts.settings)),
        group("Logo", true, logo_rows(facts.settings)),
        group("Lyrics", false, lyrics_rows(facts.settings, facts.offset)),
        group("Beat and visualizer", false, beat_rows(facts.settings)),
        group("Background", true, background_rows(facts.settings, &facts.background)),
        group("Share your look", true, profile_rows(facts.shared)),
        group("Players", false, player_rows(facts.settings, facts.seen)),
        group("Volume boost", false, boost_rows(facts.settings, facts.seen)),
        group("Overlay", true, overlay_rows(facts)),
    ]
}

fn style_rows(s: &Settings) -> Vec<Row> {
    let usual = Settings::default();
    let fades = s.idle_opacity < 1.0;
    let folded = |f| if f == Folded::Pill { "Pill" } else { "Logo" };
    let size = slider(s.card_zoom, (*place::ZOOM.start(), *place::ZOOM.end(), 0.05), usual.card_zoom, percent, Do::CardSize);
    let delay = slider(
        s.idle_delay_ms as f32 / 1000.0,
        (1.0, 20.0, 1.0),
        usual.idle_delay_ms as f32 / 1000.0,
        |v| format!("{v} s"),
        |v| set(move |s| s.idle_delay_ms = (v * 1000.0) as u32),
    );
    let opacity = slider(s.idle_opacity, (0.2, 0.95, 0.05), usual.idle_opacity, percent, |v| set(move |s| s.idle_opacity = v));
    let fade = set(move |s| s.idle_opacity = if fades { 1.0 } else { Settings::default().idle_opacity });
    vec![
        Row::new("Look of the pill and the card", "", Kind::Skins(s.skin), &["skin"]).words("skin theme"),
        Row::new("Folds into", "What's left when the card closes.", choice(&[Folded::Pill, Folded::Logo], s.folded, folded, Do::Fold), &["folded"]),
        Row::new("Card size", "Or pull the bar at the card's edge.", once_let_go(size), &["card_zoom"]).words("zoom scale larger smaller"),
        Row::new("Fade while not used", "", Kind::Switch(fades, fade), &["idle_opacity"]).words("idle transparent opacity"),
        Row::new("Fade after", "", Kind::Slider(delay), &["idle_delay_ms"]).words("idle delay seconds").when(fades),
        Row::new("Faded opacity", "", Kind::Slider(opacity), &["idle_opacity"]).words("idle transparent see-through").when(fades),
    ]
}

fn logo_rows(s: &Settings) -> Vec<Row> {
    let size = slider(s.logo_size, (0.6, 2.0, 0.05), Settings::default().logo_size, percent, |v| set(move |s| s.logo_size = v));
    let picture = Kind::Source(Picture::Logo, s.logo_picture.clone(), None);
    vec![
        Row::new("", "", Kind::Logos(s.logo, s.logo_size), &["logo"]).words("preview"),
        Row::new("Finish", "", choice(LogoFinish::ALL, s.logo_finish, LogoFinish::label, |f| set(move |s| s.logo_finish = f)), &["logo_finish"]),
        Row::new("Colour", "", choice(LogoColor::ALL, s.logo_color, LogoColor::label, |c| set(move |s| s.logo_color = c)), &["logo_color"]).words("color"),
        Row::new("Logo size", "", Kind::Slider(size), &["logo_size"]),
        Row::new("Own picture", "From the web or this PC. One with a see-through background looks best.", picture, &["logo_picture"])
            .words("image file link paste"),
        Row::new("Motion", "How the emblem or your picture moves on the beats. Beat reaction must be on.", choice(LogoMotion::ALL, s.logo_motion, LogoMotion::label, |m| set(move |s| s.logo_motion = m)), &["logo_motion"])
            .words("animation dance spin bounce float move")
            .when(s.logo.moves_on_beats()),
    ]
}

fn lyrics_rows(s: &Settings, offset: Option<f64>) -> Vec<Row> {
    let sizes = choice(&LyricsSize::ALL, s.lyrics_size, LyricsSize::label, |size| Do::Act(TrayAction::SetLyricsSize(size)));
    let see_through = Kind::Switch(s.lyrics_see_through, Do::Act(TrayAction::ToggleSeeThrough));
    let moved = offset.unwrap_or(0.0);
    let timing = Kind::Stepper(
        lyrics_view::nudge_text(moved),
        Do::Nudge(-lyrics_view::NUDGE_MS),
        Do::Nudge(lyrics_view::NUDGE_MS),
        (moved != 0.0).then_some(Do::Nudge(-moved)),
    );
    let about = if offset.is_some() { "For this song, until the overlay quits." } else { "While a song with synced lyrics plays." };
    vec![
        Row::new("Show lyrics", "The sung line, by the pill and on the card.", Kind::Switch(s.lyrics, Do::Act(TrayAction::ToggleLyrics)), &["lyrics"]),
        Row::new("Lyrics size", "", sizes, &["lyrics_size"]).when(s.lyrics),
        Row::new("See-through lyrics", "The large lyrics without the card behind them.", see_through, &["lyrics_see_through"])
            .words("transparent")
            .when(s.lyrics),
        Row::new("Timing", about, timing, &[]).words("sync offset sooner later early late").when(offset.is_some()),
    ]
}

fn beat_rows(s: &Settings) -> Vec<Row> {
    let mut rows = vec![Row::new("Visualizer", "Moves with the music.", Kind::Switch(s.visualizer, Do::Act(TrayAction::ToggleVisualizer)), &["visualizer"])];
    // As in the menu: only for who switched the other visualizer on in the settings file.
    if s.new_visualizer {
        let styles = choice(&VisualizerStyle::ALL, s.visualizer_style, VisualizerStyle::label, |style| set(move |s| s.pick_visualizer(style)));
        rows.push(Row::new("Visualizer style", "", styles, &["visualizer_style", "visualizer"]));
    }
    let beats = Kind::Switch(s.beat_reaction, Do::Act(TrayAction::ToggleBeatReaction));
    rows.push(Row::new("Beat reaction", "The overlay grows a little on every beat.", beats, &["beat_reaction"]));
    let light = switch(s.spotlight, |s| &mut s.spotlight);
    rows.push(Row::new("Light around the mouse", "Follows it along the overlay's edge.", light, &["spotlight"]).words("spotlight glow"));
    rows
}

fn background_rows(s: &Settings, status: &Status) -> Vec<Row> {
    let usual = Settings::default();
    let some = !s.background.is_empty();
    let failed = if let Status::Failed(error) = status { Some(error.clone()) } else { None };
    let about = "GIF, PNG, JPEG or WebP, from the web or this PC. Without one it's the song's artwork, blurred.";
    let dim = slider(s.background_dim, (0.0, 0.9, 0.05), usual.background_dim, percent, |v| set(move |s| s.background_dim = v));
    let points = |v: f32| if v < 0.5 { "Off".into() } else { format!("{v:.0}") };
    let blur = slider(s.background_blur, (0.0, 40.0, 1.0), usual.background_blur, points, |v| set(move |s| s.background_blur = v));
    let color = slider(s.background_color, (0.0, 2.0, 0.05), usual.background_color, percent, |v| set(move |s| s.background_color = v));
    let zoom = slider(s.background_zoom, (1.0, 4.0, 0.05), usual.background_zoom, percent, |v| set(move |s| s.background_zoom = v));
    let tints = switch(s.background_tints, |s| &mut s.background_tints);
    let mut rows = Vec::new();
    if some {
        rows.push(Row::new("", "", Kind::Preview, &[]).words("preview"));
    }
    rows.extend([
        Row::new("Picture", about, Kind::Source(Picture::Background, s.background.clone(), failed), &["background"]).words("image file link paste wallpaper"),
        Row::new("Darken", "", Kind::Slider(dim), &["background_dim"]).words("dim brightness").when(some),
        Row::new("Blur", "", once_let_go(blur), &["background_blur"]).when(some),
        Row::new("Colour strength", "", once_let_go(color), &["background_color"]).words("color saturation").when(some),
        Row::new("Zoom", "", Kind::Slider(zoom), &["background_zoom"]).when(some),
        Row::new("Use the picture's colours", "For buttons and highlights, instead of the artwork's.", tints, &["background_tints"])
            .words("color tint")
            .when(some),
    ]);
    rows
}

fn player_rows(s: &Settings, seen: &[Player]) -> Vec<Row> {
    let mut rows: Vec<Row> = seen
        .iter()
        .map(|player| {
            let note = player.note().map(|note| format!("{}{}.", note[..1].to_uppercase(), &note[1..])).unwrap_or_default();
            let on = s.players.allows(&player.id, player.kind);
            Row::new(&player.name, &note, Kind::Switch(on, Do::Act(TrayAction::TogglePlayer(player.id.clone()))), &["players"]).key(&player.id)
        })
        .collect();
    if rows.is_empty() {
        rows.push(Row::new("", "Players show up here once they play something.", Kind::Text, &["players"]));
    }
    let browsers = Kind::Switch(s.players.browsers, Do::Act(TrayAction::ToggleBrowsers));
    rows.push(Row::new("Browser tabs", "SoundCloud, YouTube Music and other sites.", browsers, &["players"]).words("show"));
    rows
}

fn boost_rows(s: &Settings, seen: &[Player]) -> Vec<Row> {
    // Players in the order they were met, then those not met in this run.
    let met = |id: &str| seen.iter().position(|player| player.id == id);
    let mut boosts: Vec<(&String, f32)> = s.boosts.iter().map(|(id, boost)| (id, *boost)).collect();
    boosts.sort_by_key(|(id, _)| (met(id).unwrap_or(usize::MAX), *id));
    let mut rows: Vec<Row> = boosts
        .into_iter()
        .map(|(id, boost)| {
            let name = met(id).map_or(id.trim_end_matches(".exe"), |at| &seen[at].name);
            let app = id.clone();
            let pick = move |v: f32| {
                let app = app.clone();
                set(move |s| s.set_boost(&app, v))
            };
            Row::new(name, "", once_let_go(slider(boost, (1.0, 2.0, 0.05), 1.0, percent, pick)), &["boosts"]).words("loud").key(id)
        })
        .collect();
    let about = if rows.is_empty() {
        "Pull a player's volume past 100% on the card, and it's listed here."
    } else {
        "Set with a player's volume on the card, past 100%. Back at 100%, a player leaves this list."
    };
    rows.push(Row::new("", about, Kind::Text, &["boosts"]).words("loud"));
    rows
}

fn profile_rows((note, undo): (Option<&str>, bool)) -> Vec<Row> {
    let code = vec![("Copy code", Chip::Plain, Do::CopyCode), ("Paste code", Chip::Plain, Do::PasteCode)];
    let file = vec![("Save file…", Chip::Plain, Do::SaveProfile), ("Open file…", Chip::Plain, Do::OpenProfile)];
    let words = "profile share send friend export import copy paste code file";
    let mut rows = vec![
        Row::new("Profile code", "Your style, logo, background, lyrics and equalizer in one line of text.", Kind::Buttons(code), &[]).words(words),
        Row::new("Profile file", "The same, with the pictures from this PC in it too.", Kind::Buttons(file), &[]).words(words),
    ];
    match (note, undo) {
        (Some(note), true) => rows.push(Row::new("", note, Kind::Button("Undo", Chip::Plain, Do::UndoProfile), &[]).key("profile-undo").words(words)),
        (Some(note), false) => rows.push(Row::new("", note, Kind::Text, &[]).key("profile-note").words(words)),
        (None, _) => {}
    }
    rows
}

fn overlay_rows(facts: &Facts) -> Vec<Row> {
    let confirm = facts.confirm;
    let position = Kind::Button("Reset position", Chip::Plain, Do::Act(TrayAction::ResetPosition));
    let (label, look) = if confirm { ("Really reset?", Chip::Danger) } else { ("Reset all", Chip::Plain) };
    let leave = vec![
        ("Hide", Chip::Plain, Do::Act(TrayAction::ShowHide)),
        ("Restart", Chip::Plain, Do::Act(TrayAction::Restart)),
        ("Quit", Chip::Risky, Do::Act(TrayAction::Quit)),
    ];
    let version = concat!("Music Overlayer, Rust ", env!("CARGO_PKG_VERSION"), ". Hidden, it comes back with a click on its tray icon.");
    let mut rows = Vec::new();
    if let Some(newer) = facts.newer {
        let get = Kind::Button("Get it", Chip::Picked, Do::GetUpdate(newer.page.clone()));
        rows.push(Row::new(&format!("Version {} is out", newer.version), "Download it from its page, then open it in place of this one.", get, &[]).key("update").words("update new version download"));
    }
    rows.extend([
        Row::new("", "", Kind::Usage, &[]).words("cpu memory performance usage"),
        Row::new("Sounds", "A soft click on buttons, and a ding when a new version is out.", switch(facts.settings.sounds, |s| &mut s.sounds), &["sounds"]).words("sfx audio click ding mute"),
        Row::new("Position", "Back to the top right of the main screen.", position, &["window_x", "window_y"]).words("move place"),
        Row::new("All settings", "As they were at first. Your presets and the overlay's place stay.", Kind::Button(label, look, Do::ResetAll), &[])
            .words("defaults restore"),
        Row::new("", "", Kind::Buttons(leave), &[]).words("close exit"),
        Row::new("", version, Kind::Text, &[]).words("version about tray"),
    ]);
    rows
}

/// Only the rows with every word searched for, in their groups.
fn find(mut groups: Vec<Group>, query: &str) -> Vec<Group> {
    for group in &mut groups {
        group.rows.retain(|row| row.matches(group.title, query));
    }
    groups.retain(|group| !group.rows.is_empty());
    groups
}

/// The settings as they were at first, but for what isn't one: the presets, the place, and what
/// the audio side still has to give back.
fn reset(settings: &mut Settings) {
    let old = std::mem::take(settings);
    *settings = Settings {
        window_x: old.window_x,
        window_y: old.window_y,
        new_visualizer: old.new_visualizer,
        eq: EqSettings { user_presets: old.eq.user_presets, ..EqSettings::default() },
        whispering: old.whispering,
        routed_apps: old.routed_apps,
        cable_installed_at: old.cable_installed_at,
        announced_version: old.announced_version,
        levels_before: old.levels_before,
        levels_chosen: old.levels_chosen,
        ..Settings::default()
    };
}

/// Chips from left to right, in as many lines as it takes, and the room they need.
fn flow(p: &Painter, labels: &[&str], width: f32) -> (Vec<Rect>, Vec2) {
    let (mut x, mut y, mut widest) = (0.0, 0.0, 0.0_f32);
    let mut chips = Vec::new();
    for label in labels {
        let w = chip_width(p, label);
        if x > 0.0 && x + w > width {
            (x, y) = (0.0, y + CHIP_H + CHIP_GAP);
        }
        chips.push(Rect::from_min_size(pos2(x, y), vec2(w, CHIP_H)));
        widest = widest.max(x + w);
        x += w + CHIP_GAP;
    }
    (chips, vec2(widest, y + CHIP_H))
}

fn chip_width(p: &Painter, label: &str) -> f32 {
    paint::line(p, label, CHIP).size().x + 2.0 * CHIP_PAD
}

/// Where a row's parts go, from its top left.
struct Parts {
    label: Option<Arc<Galley>>,
    hint: Option<Arc<Galley>>,
    /// The control, beside the text or under it.
    control: Rect,
    /// The middle of the text, and of a control beside it.
    middle: f32,
    height: f32,
}

impl Parts {
    fn text_height(&self) -> f32 {
        [&self.label, &self.hint].into_iter().flatten().map(|galley| galley.size().y).sum()
    }
}

fn parts(p: &Painter, row: &Row, width: f32) -> Parts {
    let (mut beside, mut under) = (0.0, 0.0);
    match &row.kind {
        Kind::Switch(..) => beside = 28.0,
        Kind::Choice(choices, _) => {
            let labels: Vec<&str> = choices.iter().map(|choice| choice.0).collect();
            let size = flow(p, &labels, width).1;
            if size.y <= CHIP_H && size.x <= width * 0.5 { beside = size.x } else { under = size.y }
        }
        Kind::Slider(_) => beside = (width * 0.56).min(SLIDER_MOST),
        Kind::Stepper(..) => beside = STEPPER_W,
        Kind::Button(label, ..) => beside = chip_width(p, label),
        Kind::Buttons(_) => under = BUTTON_H,
        Kind::Skins(_) => under = SKIN_H,
        Kind::Logos(..) => under = LOGO_TILE_H * 2.0 + TILE_GAP,
        Kind::Preview => under = PREVIEW_H,
        Kind::Source(..) => under = FIELD_H + UNDER + BUTTON_H,
        Kind::Usage => under = menu::USAGE_H,
        Kind::Text => {}
    }
    let room = if beside > 0.0 { width - beside - BESIDE } else { width };
    let label = (!row.label.is_empty()).then(|| paint::truncated(p, &row.label, LABEL, room, Align::LEFT));
    let hint = match &row.kind {
        Kind::Source(_, _, Some(problem)) => problem,
        _ => &row.hint,
    };
    let hint = (!hint.is_empty()).then(|| paint::wrapped(p, hint, HINT, room, 3, Align::LEFT));
    let mut parts = Parts { label, hint, control: Rect::ZERO, middle: 0.0, height: 0.0 };
    let text = match parts.text_height() {
        0.0 => 0.0,
        height => height.max(ROW_LEAST),
    };
    parts.middle = ROW_PAD + text / 2.0;
    if beside > 0.0 {
        parts.control = Rect::from_center_size(pos2(width - beside / 2.0, parts.middle), vec2(beside, CHIP_H));
        parts.height = text + 2.0 * ROW_PAD;
    } else {
        let gap = if text > 0.0 && under > 0.0 { UNDER } else { 0.0 };
        parts.control = Rect::from_min_size(pos2(0.0, ROW_PAD + text + gap), vec2(width, under));
        parts.height = parts.control.bottom() + ROW_PAD;
    }
    parts
}

struct Panel {
    rect: Rect,
    /// Each row's box, as wide as what's in it.
    rows: Vec<Rect>,
}

/// A panel for each group, from the page's top left, and where the last one ends. `found`: what
/// a search left goes wherever there's room; otherwise every group has its own column.
fn lay_out(p: &Painter, groups: &[Group], width: f32, found: bool) -> (Vec<Panel>, f32) {
    let columns = if width >= TWO_COLUMNS { 2 } else { 1 };
    let wide = (width - GAP * (columns - 1) as f32) / columns as f32;
    let mut ends = vec![HEAD_H; columns];
    let mut panels = Vec::new();
    for group in groups {
        let column = match (columns, found) {
            (1, _) => 0,
            (_, false) => usize::from(group.right),
            (_, true) => usize::from(ends[1] < ends[0]),
        };
        let left = column as f32 * (wide + GAP);
        let top = ends[column];
        let mut y = top + TITLE_H;
        let mut rows = Vec::new();
        for row in &group.rows {
            let size = vec2(wide - 2.0 * PAD, parts(p, row, wide - 2.0 * PAD).height);
            rows.push(Rect::from_min_size(pos2(left + PAD, y), size));
            y += size.y;
        }
        let rect = Rect::from_min_max(pos2(left, top), pos2(left + wide, y + PANEL_BOTTOM));
        ends[column] = rect.bottom() + GAP;
        panels.push(Panel { rect, rows });
    }
    let end = panels.iter().map(|panel| panel.rect.bottom()).fold(HEAD_H, f32::max);
    (panels, end)
}

/// The logos' tiles beside their preview, in two lines; the first one has the odd one more.
fn logo_tiles(control: Rect) -> impl Iterator<Item = Rect> {
    let tiles = control.with_min_x(control.left() + LOGO_PREVIEW_W + TILE_GAP);
    let first = LogoStyle::ALL.len().div_ceil(2);
    let lines = [(tiles.with_max_y(tiles.top() + LOGO_TILE_H), first), (tiles.with_min_y(tiles.bottom() - LOGO_TILE_H), LogoStyle::ALL.len() - first)];
    lines.into_iter().flat_map(|(line, count)| shares(line, count))
}

/// `count` boxes side by side.
fn shares(rect: Rect, count: usize) -> impl Iterator<Item = Rect> {
    let width = (rect.width() - TILE_GAP * (count - 1) as f32) / count as f32;
    (0..count).map(move |index| Rect::from_min_size(rect.min + vec2((width + TILE_GAP) * index as f32, 0.0), vec2(width, rect.height())))
}

impl Slider {
    /// The value this far along, on its steps.
    fn at(&self, ratio: f32) -> f32 {
        let value = self.from + ratio.clamp(0.0, 1.0) * (self.to - self.from);
        // Whole hundredths, so 0.7 isn't kept as 0.70000005.
        (((value / self.step).round() * self.step * 100.0).round() / 100.0).clamp(self.from, self.to)
    }
}

impl App {
    fn setting_groups(&self) -> Vec<Group> {
        let synced = matches!(&self.lyrics, Lyr::Ready(result) if result.status == LyricsStatus::Found && result.synced);
        groups(&Facts {
            settings: &self.settings,
            seen: &self.snapshot.seen,
            background: self.background.status(),
            offset: synced.then(|| self.offset()),
            confirm: self.settings_view.confirm.is_some(),
            shared: (self.sharing.note.as_deref(), self.sharing.undo.is_some()),
            newer: self.newer.as_ref(),
        })
    }

    /// How high the settings are at this width. The same while searching, so the search field
    /// stays where it is.
    // The big view calls it once it scrolls.
    #[allow(dead_code)]
    pub(super) fn settings_height(&self, p: &Painter, width: f32) -> f32 {
        lay_out(p, &self.setting_groups(), width, false).1
    }

    /// Draws them in `rect` (up to its edges), which may reach past what `p` clips to: the big
    /// view scrolls.
    pub(super) fn draw_settings(&mut self, ui: &Ui, p: &Painter, rect: Rect, interactive: bool) {
        if !interactive {
            self.finish_setting(true);
            self.settings_view.held = None;
        }
        if let Some(until) = self.settings_view.confirm {
            if self.now < until {
                self.wake_in(until - self.now);
            } else {
                self.settings_view.confirm = None;
            }
        }
        self.settings_view.typing_drawn = false;
        self.draw_settings_head(ui, p, rect.with_max_y(rect.top() + HEAD_H), interactive);

        let query = self.settings_view.search.trim().to_owned();
        let found = !query.is_empty();
        let mut groups = self.setting_groups();
        if found {
            groups = find(groups, &query);
        }
        if groups.is_empty() {
            let text = paint::truncated(p, &format!("Nothing found for “{query}”"), LABEL, rect.width(), Align::LEFT);
            paint::text(p, &text, pos2(rect.center().x - text.size().x / 2.0, rect.top() + HEAD_H + 26.0), white(0.7), Fx::default());
        }
        let (panels, _) = lay_out(p, &groups, rect.width(), found);
        let seen = p.clip_rect();
        let mut todo = None;
        for (group, panel) in groups.into_iter().zip(panels) {
            let at = panel.rect.translate(rect.min.to_vec2());
            if !at.intersects(seen) {
                continue;
            }
            self.draw_panel(p, at, RADIUS);
            let title = paint::line(p, group.title, Style::new(13.5, Weight::Extrabold, 18.0).tracking(-0.005));
            paint::text(p, &title, at.min + vec2(PAD, 12.0), self.palette.tint, Fx::default());
            for (row, place) in group.rows.into_iter().zip(panel.rows) {
                let place = place.translate(rect.min.to_vec2());
                if place.intersects(seen) {
                    let id = format!("setting {} {}", group.title, row.key);
                    let done = self.draw_setting(ui, p, place, &id, row, interactive);
                    todo = todo.or(done);
                }
            }
        }

        // Scrolled or searched away: nobody would see what's typed, or dragged.
        if !self.settings_view.typing_drawn {
            self.finish_setting(true);
        }
        if self.settings_view.held.is_some() && !ui.input(|i| i.pointer.primary_down()) {
            self.settings_view.held = None;
        }
        if let Some(todo) = todo {
            self.do_setting(todo, ui.ctx());
        }
    }

    /// The view was left: the search, and what was being done, are over.
    pub(super) fn leave_settings(&mut self) {
        self.finish_setting(true);
        self.settings_view = State::default();
    }

    fn do_setting(&mut self, what: Do, ctx: &egui::Context) {
        let confirmed = self.settings_view.confirm.take().is_some();
        match what {
            Do::Act(action) => self.apply_action(action, ctx),
            Do::Set(change) => self.change_settings(change),
            Do::Fold(folded) => self.set_folded(folded),
            Do::CardSize(zoom) => self.set_card_zoom(zoom),
            Do::Nudge(step) => self.nudge_lyrics(step),
            Do::Paste(picture) => {
                if let Some(text) = pick::clipboard().filter(|text| !background::tidy(text).is_empty()) {
                    self.set_picture(picture, &text);
                }
            }
            Do::Choose(picture) => self.choose_picture(ctx, picture),
            Do::Remove(picture) => self.set_picture(picture, ""),
            Do::ResetAll if confirmed => self.change_settings(reset),
            Do::ResetAll => self.settings_view.confirm = Some(self.now + CONFIRM),
            Do::CopyCode => {
                ctx.copy_text(profile::code(&self.settings));
                self.sharing.undo = None;
                self.sharing.note = Some(if profile::leaves_pictures_out(&self.settings) {
                    "Copied. Pictures from this PC only go along in a file.".into()
                } else {
                    "Copied. Paste it to anyone with Music Overlayer.".into()
                });
            }
            Do::PasteCode => match pick::clipboard() {
                // A profile file copied in Explorer.
                Some(path) if std::path::Path::new(path.trim()).is_file() => self.start_sharing(ctx, |repaint| pick::read_profile_file(path.trim().to_owned(), repaint)),
                Some(text) => match profile::read(&text) {
                    Ok(profile) => self.use_profile(&profile),
                    Err(why) => self.sharing_failed(why),
                },
                None => self.sharing_failed("Copy someone's profile code first.".into()),
            },
            Do::SaveProfile => {
                let settings = self.settings.clone();
                self.start_sharing(ctx, move |repaint| pick::save_profile(settings, repaint));
            }
            Do::GetUpdate(page) => super::win::open_url(&page),
            Do::OpenProfile => self.start_sharing(ctx, |repaint| pick::open_profile(repaint)),
            Do::UndoProfile => {
                if let Some(before) = self.sharing.undo.take() {
                    self.put_settings(before);
                    self.sharing.note = Some("Back as it was.".into());
                }
            }
        }
        self.moving = true;
    }

    /// Starts a profile dialog, unless one is open already.
    fn start_sharing(&mut self, ctx: &egui::Context, start: impl FnOnce(Box<dyn Fn() + Send>) -> Receiver<pick::Shared>) {
        if self.sharing.job.is_none() {
            let ctx = ctx.clone();
            self.sharing.job = Some(start(Box::new(move || ctx.request_repaint())));
        }
    }

    /// Every frame: what came of a profile dialog.
    pub(super) fn poll_sharing(&mut self) {
        let Some(job) = &self.sharing.job else { return };
        let done = match job.try_recv() {
            Ok(done) => done,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.sharing.job = None;
                return;
            }
        };
        self.sharing.job = None;
        match done {
            pick::Shared::Saved(name) => {
                self.sharing.undo = None;
                self.sharing.note = Some(format!("Saved as {name}."));
            }
            pick::Shared::Opened(profile) => self.use_profile(&profile),
            pick::Shared::Failed(why) => self.sharing_failed(why),
        }
        self.moving = true;
    }

    fn sharing_failed(&mut self, why: String) {
        self.sharing.undo = None;
        self.sharing.note = Some(why);
    }

    /// Takes on a profile's look and sound; it can be undone.
    fn use_profile(&mut self, profile: &profile::Profile) {
        let before = self.settings.clone();
        self.put_settings(profile.apply(&before));
        self.sharing.note = Some("Profile used.".into());
        self.sharing.undo = Some(before);
    }

    /// These settings, all at once, with the window following.
    fn put_settings(&mut self, after: Settings) {
        let (folded, zoom) = (after.folded, after.card_zoom);
        self.change_settings(move |s| *s = Settings { folded: s.folded, card_zoom: s.card_zoom, ..after });
        self.set_folded(folded);
        self.set_card_zoom(zoom);
    }

    /// Opens the file dialog, unless it's open already.
    pub(super) fn choose_picture(&mut self, ctx: &egui::Context, picture: Picture) {
        if self.picking.is_none() {
            let ctx = ctx.clone();
            self.picking = Some((picture, pick::picture(move || ctx.request_repaint())));
        }
    }

    /// Uses this link or path, or none.
    pub(super) fn set_picture(&mut self, picture: Picture, source: &str) {
        match picture {
            Picture::Background => self.set_background(source),
            Picture::Logo => {
                let source = background::tidy(source);
                self.change_settings(|s| {
                    // Picking one is asking to see it.
                    if !source.is_empty() {
                        s.logo = LogoStyle::Own;
                    } else if s.logo == LogoStyle::Own {
                        s.logo = LogoStyle::default();
                    }
                    s.logo_picture = source;
                });
            }
        }
    }

    fn source_of(&self, picture: Picture) -> &String {
        match picture {
            Picture::Background => &self.settings.background,
            Picture::Logo => &self.settings.logo_picture,
        }
    }

    fn start_setting(&mut self, field: Field) {
        self.finish_setting(true);
        let text = match field {
            Field::Search => self.settings_view.search.clone(),
            Field::Picture(picture) => self.source_of(picture).clone(),
        };
        self.settings_view.typing = Some((field, Typing::new(text)));
        if let Some(window) = self.window {
            window.set_typing(true);
        }
        self.moving = true;
    }

    /// Ends the typing: `keep` uses what was typed, otherwise a picture stays as it was and the
    /// search is cleared.
    fn finish_setting(&mut self, keep: bool) {
        let Some((field, typing)) = self.settings_view.typing.take() else { return };
        if let Some(window) = self.window {
            window.set_typing(false);
        }
        self.moving = true;
        match field {
            Field::Search if keep => {}
            Field::Search => self.settings_view.search.clear(),
            Field::Picture(picture) => {
                if keep && background::tidy(&typing.text) != *self.source_of(picture) {
                    self.set_picture(picture, &typing.text);
                }
            }
        }
    }

    /// Takes the mouse in the part of `rect` that can be seen.
    fn touch(&mut self, ui: &Ui, p: &Painter, rect: Rect, id: &str, sense: Sense, live: bool) -> Option<Response> {
        let rect = rect.intersect(p.clip_rect());
        if !live || !rect.is_positive() {
            return None;
        }
        self.no_drag.push(rect);
        Some(ui.interact(rect, Id::unique(id), sense))
    }

    /// Whether something is hovered, and clicked.
    fn press(&mut self, ui: &Ui, p: &Painter, rect: Rect, id: &str, live: bool) -> (bool, bool) {
        let over = self.hovered;
        self.touch(ui, p, rect, id, Sense::click(), live).map_or((false, false), |r| (r.hovered() && over, r.clicked()))
    }

    /// A round-ended button or choice.
    #[allow(clippy::too_many_arguments)]
    fn chip(&mut self, ui: &Ui, p: &Painter, rect: Rect, id: &str, label: &str, look: Chip, live: bool) -> bool {
        let (hovered, clicked) = self.press(ui, p, rect, id, live && look != Chip::Dead);
        let (fill, ink) = match look {
            Chip::Picked => (self.palette.tint, self.palette.tint_ink),
            Chip::Danger => (RED.lerp_to_gamma(Color32::WHITE, if hovered { 0.14 } else { 0.0 }), white(1.0)),
            Chip::Risky if hovered => (RED, white(1.0)),
            Chip::Dead => (white(0.05), white(0.3)),
            _ => (white(if hovered { 0.18 } else { 0.10 }), white(if hovered { 1.0 } else { 0.85 })),
        };
        p.rect_filled(rect, rect.height() / 2.0, fill);
        let text = paint::truncated(p, label, CHIP, rect.width() - 8.0, Align::LEFT);
        paint::text(p, &text, rect.center() - text.size() / 2.0, ink, Fx::default());
        clicked
    }

    fn draw_settings_head(&mut self, ui: &Ui, p: &Painter, head: Rect, live: bool) {
        if !head.intersects(p.clip_rect()) {
            return;
        }
        let middle = head.top() + 16.0;
        let title = paint::line(p, "Settings", Style::new(16.0, Weight::Extrabold, 22.0).tracking(-0.01));
        paint::text(p, &title, pos2(head.left() + PAD, middle - title.size().y / 2.0), white(1.0), Fx::default());
        let width = SEARCH_W.min(head.width() - title.size().x - 24.0);
        let field = Rect::from_min_max(pos2(head.right() - width, middle - 16.0), pos2(head.right(), middle + 16.0));
        self.draw_search(ui, p, field, live);
    }

    fn draw_search(&mut self, ui: &Ui, p: &Painter, rect: Rect, live: bool) {
        let radius = rect.height() / 2.0;
        p.rect_filled(rect, radius, black(0.34));
        p.rect_stroke(rect, radius, Stroke::new(1.0, white(0.07)), StrokeKind::Inside);
        let clear = Rect::from_center_size(pos2(rect.right() - 16.0, rect.center().y), Vec2::splat(22.0));
        let filled = !self.settings_view.search.is_empty();
        let text = Rect::from_min_max(pos2(rect.left() + 22.0, rect.top()), pos2(if filled { clear.left() } else { rect.right() }, rect.bottom()));
        self.draw_setting_field(ui, p, rect, text, Field::Search, live);
        paint::icon(p, Icon::Search, pos2(rect.left() + 18.0, rect.center().y), 14.0, white(0.6), 2.4);
        if filled {
            let (hovered, clicked) = self.press(ui, p, clear, "settings search clear", live);
            paint::icon(p, Icon::X, clear.center(), 13.0, white(if hovered { 1.0 } else { 0.65 }), 2.6);
            if clicked {
                self.finish_setting(true);
                self.settings_view.search.clear();
                self.moving = true;
            }
        }
    }

    /// What can be typed in: the search, a link or a path. `text`: the part of its box `rect` for
    /// the text.
    fn draw_setting_field(&mut self, ui: &Ui, p: &Painter, rect: Rect, text: Rect, field: Field, live: bool) {
        let search = field == Field::Search;
        let radius = if search { rect.height() / 2.0 } else { 9.0 };
        let inside = Rect::from_center_size(text.center(), vec2(text.width() - 20.0, 16.0));
        if let Some((typed, typing)) = &mut self.settings_view.typing
            && *typed == field
        {
            p.rect_filled(rect, radius, black(0.3));
            p.rect_stroke(rect, radius, Stroke::new(1.0, paint::with_alpha(self.palette.tint, 0.8)), StrokeKind::Inside);
            self.no_drag.push(rect.intersect(p.clip_rect()));
            // With only a sliver of it in sight, the typing ends.
            self.settings_view.typing_drawn = p.clip_rect().contains(rect.center());
            let (id, hint, most) =
                if search { ("settings-search", "Search settings", SEARCH_MOST) } else { ("settings-source", menu::SOURCE_HINT, background::SOURCE_MAX) };
            let typed = typing.edit(ui, p.clip_rect(), inside, id, hint, most);
            if search {
                self.settings_view.search.clone_from(&typing.text);
            }
            match typed {
                // The text cursor blinks.
                Typed::Going => self.wake_in(0.5),
                Typed::Done | Typed::Away => self.finish_setting(true),
                Typed::Escaped => self.finish_setting(false),
            }
            return;
        }
        let (hovered, clicked) = self.press(ui, p, text, &format!("settings field {field:?}"), live);
        if hovered || !search {
            p.rect_filled(rect, radius, white(if hovered && !search { 0.13 } else { 0.08 }));
        }
        let (shown, empty) = match field {
            Field::Search => (&self.settings_view.search, "Search settings"),
            Field::Picture(picture) => (self.source_of(picture), "Click to type a link or a file's path"),
        };
        let (shown, ink) = if shown.is_empty() { (empty, 0.55) } else { (shown.as_str(), 0.92) };
        let galley = paint::truncated(p, shown, Style::new(12.5, Weight::Medium, 16.0), inside.width(), Align::LEFT);
        paint::text(p, &galley, pos2(inside.left(), rect.center().y - galley.size().y / 2.0), white(ink), Fx::default());
        if clicked {
            self.start_setting(field);
        }
    }

    /// One row. Gives what was asked for, if anything was.
    fn draw_setting(&mut self, ui: &Ui, p: &Painter, rect: Rect, id: &str, row: Row, live: bool) -> Option<Do> {
        // Picking is quieter than pressing; a slider, dragged, makes none.
        let sound = match row.kind {
            Kind::Slider(_) => None,
            Kind::Choice(..) | Kind::Switch(..) | Kind::Skins(_) | Kind::Logos(..) => Some(crate::sound::Sound::Select),
            _ => Some(crate::sound::Sound::Press),
        };
        let done = self.draw_setting_row(ui, p, rect, id, row, live);
        if let (Some(_), Some(sound)) = (&done, sound) {
            crate::sound::play(sound);
        }
        done
    }

    fn draw_setting_row(&mut self, ui: &Ui, p: &Painter, rect: Rect, id: &str, row: Row, live: bool) -> Option<Do> {
        let mut faded = p.clone();
        if !row.on {
            faded.multiply_opacity(0.4);
        }
        let (p, live) = (&faded, live && row.on);
        let parts = parts(p, &row, rect.width());
        let middle = rect.top() + parts.middle;
        let control = parts.control.translate(rect.min.to_vec2());

        // Which of its parts was clicked.
        let mut done = None;
        if let Kind::Switch(..) = row.kind {
            // Clicked as a whole.
            let all = rect.expand2(vec2(8.0, -1.0));
            let (hovered, clicked) = self.press(ui, p, all, id, live);
            if hovered {
                p.rect_filled(all, 9.0, white(0.06));
            }
            done = clicked.then_some(0);
        }

        let mut y = middle - parts.text_height() / 2.0;
        if let Some(label) = &parts.label {
            paint::text(p, label, pos2(rect.left(), y), white(0.94), Fx::default());
            y += label.size().y;
        }
        if let Some(hint) = &parts.hint {
            let failed = matches!(&row.kind, Kind::Source(_, _, Some(_)));
            paint::text(p, hint, pos2(rect.left(), y), if failed { PINK } else { white(0.58) }, Fx::default());
        }

        match &row.kind {
            Kind::Switch(on, _) => self.draw_small_switch(p, id, pos2(rect.right(), middle), *on),
            Kind::Choice(choices, at) => {
                let labels: Vec<&str> = choices.iter().map(|choice| choice.0).collect();
                for (index, chip) in flow(p, &labels, rect.width()).0.into_iter().enumerate() {
                    let look = if index == *at { Chip::Picked } else { Chip::Plain };
                    let chip = chip.translate(control.min.to_vec2());
                    if self.chip(ui, p, chip, &format!("{id} {index}"), labels[index], look, live) && index != *at {
                        done = Some(index);
                    }
                }
            }
            Kind::Slider(slider) => return self.draw_setting_slider(ui, p, control, id, slider, live),
            Kind::Stepper(value, _, _, back) => {
                let side = Vec2::splat(CHIP_H - 2.0);
                let less = Rect::from_center_size(pos2(control.left() + side.x / 2.0, middle), side);
                let more = Rect::from_center_size(pos2(control.right() - side.x / 2.0, middle), side);
                for (index, icon, arrow) in [(0, Icon::ChevronLeft, less), (1, Icon::ChevronRight, more)] {
                    let (hovered, clicked) = self.press(ui, p, arrow, &format!("{id} {index}"), live);
                    p.rect_filled(arrow, 8.0, white(if hovered { 0.18 } else { 0.10 }));
                    paint::icon(p, icon, arrow.center(), 13.0, white(0.9), 2.4);
                    done = done.or(clicked.then_some(index));
                }
                let between = Rect::from_min_max(less.right_top() + vec2(3.0, 0.0), more.left_bottom() - vec2(3.0, 0.0));
                let (hovered, clicked) = self.press(ui, p, between, &format!("{id} 2"), live && back.is_some());
                if hovered {
                    p.rect_filled(between, 8.0, white(0.08));
                }
                done = done.or(clicked.then_some(2));
                let text = paint::line(p, value, CHIP);
                paint::text(p, &text, between.center() - text.size() / 2.0, white(0.92), Fx::default());
            }
            Kind::Button(label, look, _) => done = self.chip(ui, p, control, id, label, *look, live).then_some(0),
            Kind::Buttons(buttons) => {
                for (index, (button, (label, look, _))) in shares(control, buttons.len()).zip(buttons).enumerate() {
                    if self.chip(ui, p, button, &format!("{id} {index}"), label, *look, live) {
                        done = Some(index);
                    }
                }
            }
            Kind::Skins(picked) => {
                for (tile, &skin) in shares(control, Skin::ALL.len()).zip(Skin::ALL) {
                    let clicked = self.draw_tile(ui, p, tile, &format!("{id} {skin:?}"), skin.label(), skin == *picked, live);
                    self.draw_skin_preview(p, Rect::from_min_max(tile.min + vec2(6.0, 6.0), tile.max - vec2(6.0, 21.0)), skin);
                    if clicked {
                        return Some(set(move |s| s.skin = skin));
                    }
                }
            }
            Kind::Logos(picked, size) => {
                let preview = control.with_max_x(control.left() + LOGO_PREVIEW_W);
                p.rect_filled(preview, 12.0, black(0.28));
                // Its size against the largest one, which fills the box.
                self.draw_logo_preview(p, Rect::from_center_size(preview.center(), Vec2::splat(42.0 * size)), *picked);
                for (tile, &logo) in logo_tiles(control).zip(LogoStyle::ALL) {
                    let clicked = self.draw_tile(ui, p, tile, &format!("{id} {logo:?}"), logo.label(), logo == *picked, live);
                    self.draw_logo_preview(p, Rect::from_center_size(pos2(tile.center().x, tile.top() + 20.0), Vec2::splat(28.0)), logo);
                    if clicked {
                        return Some(set(move |s| s.logo = logo));
                    }
                }
            }
            Kind::Preview => {
                p.rect_filled(control, 12.0, white(0.06));
                let shown = self.picture_alpha.value(self.now);
                if shown < 1.0 {
                    let text = if self.background.status() == Status::Loading { "Loading…" } else { "No picture" };
                    let text = paint::line(p, text, HINT);
                    paint::text(p, &text, control.center() - text.size() / 2.0, white(0.6 * (1.0 - shown)), Fx::default());
                }
                self.draw_picture(p, control, 12.0, shown);
            }
            Kind::Source(picture, source, _) => {
                let field = control.with_max_y(control.top() + FIELD_H);
                self.draw_setting_field(ui, p, field, field, Field::Picture(*picture), live);
                let buttons = [("Paste", Do::Paste(*picture)), ("Choose file…", Do::Choose(*picture)), ("Remove", Do::Remove(*picture))];
                let line = control.with_min_y(control.bottom() - BUTTON_H);
                for (button, (label, what)) in shares(line, buttons.len()).zip(buttons) {
                    let look = if label == "Remove" && source.is_empty() { Chip::Dead } else { Chip::Plain };
                    if self.chip(ui, p, button, &format!("{id} {label}"), label, look, live) {
                        return Some(what);
                    }
                }
            }
            Kind::Usage => self.draw_usage(ui, p, control),
            Kind::Text => {}
        }
        row.kind.action(done?)
    }

    /// A tile to pick something by its picture, which goes above the label. True when another
    /// one was picked.
    #[allow(clippy::too_many_arguments)]
    fn draw_tile(&mut self, ui: &Ui, p: &Painter, tile: Rect, id: &str, label: &str, picked: bool, live: bool) -> bool {
        let (hovered, clicked) = self.press(ui, p, tile, id, live);
        p.rect_filled(tile, 12.0, white(if hovered || picked { 0.13 } else { 0.06 }));
        if picked {
            p.rect_stroke(tile, 12.0, Stroke::new(1.5, self.palette.tint), StrokeKind::Inside);
        }
        let text = paint::truncated(p, label, TILE, tile.width() - 4.0, Align::LEFT);
        let ink = if picked { self.palette.tint } else { white(if hovered { 1.0 } else { 0.75 }) };
        paint::text(p, &text, pos2(tile.center().x - text.size().x / 2.0, tile.bottom() - 18.0), ink, Fx::default());
        clicked && !picked
    }

    fn draw_setting_slider(&mut self, ui: &Ui, p: &Painter, rect: Rect, id: &str, slider: &Slider, live: bool) -> Option<Do> {
        let bar = rect.with_max_x(rect.right() - SLIDER_VALUE);
        let track = Rect::from_center_size(bar.center(), vec2(bar.width() - 2.0 * THUMB, 3.0));
        let mut value = slider.value;
        let mut done = None;
        let (mut hovered, mut dragged) = (false, false);
        if let Some(response) = self.touch(ui, p, bar, id, Sense::click_and_drag(), live) {
            hovered = response.hovered() && self.hovered;
            dragged = response.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
            if dragged {
                let x = ui.input(|i| i.pointer.interact_pos()).map_or(track.left(), |at| at.x);
                value = slider.at((x - track.left()) / track.width());
                self.settings_view.held = Some((id.to_owned(), value));
                if slider.live && value != slider.value {
                    done = Some((slider.set)(value));
                }
            } else if let Some((_, held)) = self.settings_view.held.take_if(|(held, _)| held == id) {
                value = held;
                if value != slider.value {
                    done = Some((slider.set)(value));
                }
            }
            if response.double_clicked() {
                value = slider.usual;
                done = Some((slider.set)(value));
            }
        }
        let ratio = ((value - slider.from) / (slider.to - slider.from)).clamp(0.0, 1.0);
        let thumb = pos2(track.left() + track.width() * ratio, track.center().y);
        p.rect_filled(track, 1.5, white(0.16));
        p.rect_filled(track.with_max_x(thumb.x), 1.5, self.palette.tint);
        let grow = self.spring(id, if dragged || hovered { 1.15 } else { 1.0 }, anim::PRESS);
        p.circle_filled(thumb + vec2(0.0, 1.0), (THUMB + 0.5) * grow, black(0.3));
        p.circle_filled(thumb, THUMB * grow, white(1.0));
        let text = paint::line(p, &(slider.text)(value), CHIP);
        let ink = white(if dragged { 1.0 } else { 0.85 });
        paint::text(p, &text, pos2(rect.right() - text.size().x, rect.center().y - text.size().y / 2.0), ink, Fx::default());
        done
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::model::{EqUserPreset, PlayerKind};

    /// The fields of `Settings` that aren't on the page, and why.
    const NOT_HERE: [(&str, &str); 8] = [
        ("eq", "on the equalizer above"),
        ("new_visualizer", "only in the settings file, as the menu has it"),
        ("whispering", "kept by the audio side"),
        ("routed_apps", "kept by the audio side"),
        ("cable_installed_at", "kept by the audio side"),
        ("announced_version", "kept by the update check"),
        ("levels_before", "kept by the audio side"),
        ("levels_chosen", "kept by the audio side"),
    ];

    /// With everything that adds a row.
    fn full() -> Settings {
        let mut settings = Settings { new_visualizer: true, background: "C:\\a.png".into(), ..Settings::default() };
        settings.set_boost("Spotify.exe", 1.5);
        settings
    }

    fn all(settings: &Settings) -> Vec<Group> {
        let seen = [Player { id: "Spotify.exe".into(), name: "Spotify".into(), kind: PlayerKind::Music }];
        let shared = (Some("Profile used."), true);
        let newer = crate::update::Newer { version: "9.9.9".into(), page: "https://github.com/".into() };
        groups(&Facts { settings, seen: &seen, background: Status::Failed("That isn't a picture".into()), offset: Some(250.0), confirm: false, shared, newer: Some(&newer) })
    }

    fn keys(settings: &Settings) -> serde_json::Map<String, serde_json::Value> {
        let serde_json::Value::Object(map) = serde_json::to_value(settings).unwrap() else { panic!("the settings aren't an object") };
        map
    }

    fn with_painter(check: impl Fn(&Painter)) {
        let ctx = egui::Context::default();
        super::super::fonts::install(&ctx);
        // The fonts are there from the second frame on.
        for frame in 0..2 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                if frame == 1 {
                    check(ui.painter());
                }
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn every_setting_is_on_the_page() {
        let settings = full();
        let groups = all(&settings);
        let here: BTreeSet<&str> = groups.iter().flat_map(|group| &group.rows).flat_map(|row| row.fields).copied().collect();
        let left_out: BTreeSet<&str> = NOT_HERE.iter().map(|(field, _)| *field).collect();
        let fields = keys(&Settings::default());
        for field in fields.keys() {
            let (here, left_out) = (here.contains(field.as_str()), left_out.contains(field.as_str()));
            assert!(here || left_out, "{field} can't be changed on the settings page (or add it to NOT_HERE)");
            assert!(!(here && left_out), "{field} is on the page and in NOT_HERE");
        }
        for field in here.iter().chain(&left_out) {
            assert!(fields.contains_key(*field), "there's no setting {field}");
        }
    }

    #[test]
    fn rows_change_the_settings_they_are_for() {
        let settings = full();
        let before = keys(&settings);
        let mut checked = 0;
        for row in all(&settings).into_iter().flat_map(|group| group.rows) {
            let actions: Vec<Do> = match row.kind {
                Kind::Switch(_, what) => vec![what],
                Kind::Choice(choices, at) => choices.into_iter().enumerate().filter(|(index, _)| *index != at).map(|(_, choice)| choice.1).collect(),
                Kind::Slider(slider) => vec![(slider.set)(slider.from), (slider.set)(slider.to)],
                _ => continue,
            };
            for action in actions {
                let Do::Set(change) = action else { continue };
                let mut changed = settings.clone();
                change(&mut changed);
                let after = keys(&changed);
                for (field, value) in &after {
                    assert!(*value == before[field] || row.fields.contains(&field.as_str()), "{} changes {field}", row.label);
                }
                checked += usize::from(after != before);
            }
        }
        assert!(checked > 20, "only {checked} changes were looked at");
    }

    #[test]
    fn panels_hold_their_rows_and_rows_what_is_in_them() {
        let settings = full();
        let groups = all(&settings);
        with_painter(|p| {
            for (width, columns, found) in [(900.0, 2, false), (900.0, 2, true), (TWO_COLUMNS, 2, false), (640.0, 1, false), (420.0, 1, false)] {
                let (panels, end) = lay_out(p, &groups, width, found);
                assert_eq!(panels.len(), groups.len());
                let lefts: BTreeSet<i32> = panels.iter().map(|panel| panel.rect.left() as i32).collect();
                assert_eq!(lefts.len(), columns, "at {width}");
                assert_eq!(end, panels.iter().map(|panel| panel.rect.bottom()).fold(0.0, f32::max));
                for (index, (group, panel)) in groups.iter().zip(&panels).enumerate() {
                    assert!(panel.rect.top() >= HEAD_H && panel.rect.left() >= 0.0 && panel.rect.right() <= width + 0.01);
                    for other in &panels[..index] {
                        assert!(!panel.rect.intersects(other.rect), "{} overlaps at {width}", group.title);
                    }
                    let sum: f32 = panel.rows.iter().map(|row| row.height()).sum();
                    assert!((panel.rect.height() - TITLE_H - PANEL_BOTTOM - sum).abs() < 0.05, "{} at {width}", group.title);
                    for (row, rect) in group.rows.iter().zip(&panel.rows) {
                        let name = format!("{} / {} at {width}", group.title, row.key);
                        assert!(panel.rect.contains_rect(*rect), "{name}");
                        let parts = parts(p, row, rect.width());
                        let text = parts.text_height();
                        assert!(text + parts.control.height() > 0.0, "{name} is empty");
                        assert!(parts.middle - text / 2.0 >= 0.0 && parts.middle + text / 2.0 <= parts.height, "{name}: the text");
                        let inside = Rect::from_min_size(egui::Pos2::ZERO, rect.size()).expand(0.05);
                        assert!(inside.contains_rect(parts.control), "{name}: the control");
                        for text in [&parts.label, &parts.hint].into_iter().flatten() {
                            assert!(!text.elided, "{name}: “{}” is cut", text.text());
                        }
                    }
                }
            }
        });
    }

    #[test]
    fn every_logo_has_a_tile_with_room_for_its_name() {
        let settings = full();
        let groups = all(&settings);
        with_painter(|p| {
            for width in [420.0, 640.0, 900.0, TWO_COLUMNS] {
                let (panels, _) = lay_out(p, &groups, width, false);
                let (row, rect) = groups.iter().zip(&panels).flat_map(|(group, panel)| group.rows.iter().zip(&panel.rows)).find(|(row, _)| matches!(row.kind, Kind::Logos(..))).unwrap();
                let control = parts(p, row, rect.width()).control;
                let tiles: Vec<Rect> = logo_tiles(control).collect();
                assert_eq!(tiles.len(), LogoStyle::ALL.len());
                for (tile, logo) in tiles.iter().zip(LogoStyle::ALL) {
                    assert!(control.expand(0.05).contains_rect(*tile), "{logo:?} at {width}");
                    assert!(paint::truncated(p, logo.label(), TILE, f32::INFINITY, Align::LEFT).size().x <= tile.width() - 4.0, "{logo:?} is cut at {width}");
                }
            }
        });
    }

    #[test]
    fn rows_have_keys_of_their_own() {
        for group in all(&full()) {
            let clickable: Vec<&Row> = group.rows.iter().filter(|row| !matches!(row.kind, Kind::Text | Kind::Usage | Kind::Preview)).collect();
            let keys: BTreeSet<&str> = clickable.iter().map(|row| row.key.as_str()).collect();
            assert_eq!(keys.len(), clickable.len(), "{}", group.title);
        }
    }

    #[test]
    fn search_finds_rows_by_any_of_their_words() {
        let settings = full();
        let search = |query: &str| -> Vec<(&'static str, String)> {
            find(all(&settings), query).into_iter().flat_map(|group| group.rows.into_iter().map(move |row| (group.title, row.label))).collect()
        };
        let one = |title, label: &str| vec![(title, label.to_owned())];
        assert_eq!(search("blur"), [("Background", "Picture".to_owned()), ("Background", "Blur".to_owned())]);
        assert_eq!(search("CARD size bar"), one("Style", "Card size"));
        assert_eq!(search("background  zoom"), one("Background", "Zoom"));
        assert_eq!(search("color strength"), one("Background", "Colour strength"));
        // By a choice's name, a player's, and the group's.
        assert_eq!(search("cover"), one("Logo", ""));
        assert_eq!(search("giant"), one("Lyrics", "Lyrics size"));
        assert_eq!(search("spotify"), [("Players", "Spotify".to_owned()), ("Volume boost", "Spotify".to_owned())]);
        assert_eq!(search("logo finish"), one("Logo", "Finish"));
        assert!(search("nothing like this").is_empty());
    }

    #[test]
    fn resetting_keeps_presets_the_place_and_what_audio_owes() {
        let mut settings = full();
        settings.window_x = Some(40);
        settings.window_y = Some(-7);
        settings.skin = Skin::Neon;
        settings.eq.gains[0] = 6.0;
        settings.eq.user_presets.push(EqUserPreset { id: "user-1".into(), name: "Mine".into(), gains: [1.0; 10] });
        settings.whispering.insert("Spotify.exe".into(), 0.6);
        settings.routed_apps.push("Spotify.exe".into());
        settings.cable_installed_at = Some(5);
        let old = settings.clone();
        reset(&mut settings);
        assert_eq!((settings.window_x, settings.window_y), (Some(40), Some(-7)));
        assert_eq!(settings.eq.user_presets, old.eq.user_presets);
        assert_eq!((&settings.whispering, &settings.routed_apps, settings.cable_installed_at), (&old.whispering, &old.routed_apps, Some(5)));
        assert_eq!((settings.eq.gains, settings.skin), ([0.0; 10], Skin::Classic));
        assert!(settings.background.is_empty() && settings.boosts.is_empty());
    }

    #[test]
    fn sliders_move_in_steps_between_their_ends() {
        let zoom = slider(1.0, (0.75, 1.5, 0.05), 1.0, percent, Do::CardSize);
        assert_eq!((zoom.at(-1.0), zoom.at(0.34), zoom.at(2.0)), (0.75, 1.0, 1.5));
        assert_eq!((zoom.text)(zoom.at(0.5)), "115%");
    }
}

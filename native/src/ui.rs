//! The overlay window and what it draws: the pill, the card it opens into on hover, the lyrics
//! floating by the pill and the big lyrics view, as widget.tsx and its components draw them.
//!
//! The window is a transparent box with the pill in its middle, so the card can open up or down, at
//! any size, without resizing anything; only the big view needs more (`place`). The cursor
//! watcher in `win` lets clicks through everywhere nothing is drawn. A card of another size is
//! egui's zoom, so its text stays sharp: points are then larger than the window's own, while the
//! pill and the logo always have zoom 1. Frames are only drawn while something moves or changes:
//! otherwise the next one is booked for when it's needed (a lyric line's start, the timeline's
//! next second, a hover delay running out).

mod anim;
pub mod art;
mod bars;
mod big_view;
mod card;
mod demo;
mod eq_view;
mod fonts;
mod line;
mod logo;
mod lyrics_view;
mod menu;
mod paint;
mod pick;
mod place;
mod settings_view;
mod skin;
mod spotlight;
mod visualizer;
mod volume;
mod win;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Id, Pos2, Rect, Sense, Shadow, TextureHandle, Ui, ViewportBuilder, ViewportCommand, pos2, vec2};

use crate::audio::apo::Apo;
use crate::audio::levels::Levels;
use crate::audio::music_eq::MusicEq;
use crate::lyrics::{self, Lyrics, LyricsState};
use crate::background::{Background, Status};
use crate::media::Media;
use crate::model::{
    ApoStatus, AudioApp, EqSettings, EqTarget, Folded, LyricLine, LyricsQuery, LyricsResult, LyricsStatus, MediaCommand, MediaSnapshot, MusicEqStatus, RepeatMode, Settings, VisualizerStyle,
    PlayerFilter, Track, TrayAction,
};
use crate::settings;
use crate::tray::TrayThread;

use anim::{Spring, Tween};
use art::{Art, Palette};
use line::{FitCache, Line, LineAnim, Variant};
use paint::{Icon, white};

/// The window's title: also how the window is found among this thread's windows.
const TITLE: &str = "Music Overlayer (native)";
const WIN_W: f32 = 440.0;
const WIN_H: f32 = 1060.0;
/// The window's place is saved as if it were this big (as in 1.0.0), whatever it is now.
const SAVED_W: f32 = 360.0;
const SAVED_H: f32 = 900.0;
const PILL_W: f32 = 288.0;
const PILL_H: f32 = 56.0;
const CARD_W: f32 = 320.0;
/// Space between the pill and the lyrics floating by it.
const FLOATING_GAP: f32 = 6.0;
/// The pill (and the card's width) stays this far inside the screen's work area.
const EDGE_GAP: f32 = 8.0;
/// How many points the overlay grows on a strong beat, along its longer side.
const BEAT_GROWTH: f32 = 15.0;
/// How fast a beat comes in, and how long it takes to fade: a weak one, a full one. Big hits
/// (mostly the bass) linger a little, small ones are a flick.
const BEAT_ATTACK_S: f32 = 0.012;
const BEAT_FADE_S: (f32, f32) = (0.11, 0.22);

const HOVER_DELAY: f64 = 0.3;
const COLLAPSE_DELAY: f64 = 0.6;
/// Nor should letting go of the grab bar just beside the card.
const COLLAPSE_DELAY_GRAB: f64 = 1.5;
/// Leaving the equalizer by accident while dragging a slider shouldn't close it.
const COLLAPSE_DELAY_EQ: f64 = 2.5;
/// Equalizer changes reach the audio engine this long after the last one.
const EQ_APPLY_DELAY: f64 = 0.06;
/// How long Quit waits for the players to get their volume and device back.
const SHUT_DOWN_TIMEOUT: Duration = Duration::from_secs(3);
/// While a beat is wanted but not known yet, it's looked for this often.
const BEAT_POLL: f64 = 1.0;
const WAKE_ON_TRACK_CHANGE: f64 = 3.0;
/// Switch back to the player once the card has folded away.
const RESET_VIEW_DELAY: f64 = 0.45;
const DRAG_THRESHOLD: f32 = 4.0;
/// Settings are written this long after the last change.
const SAVE_DELAY: f64 = 1.0;
/// A new song's artwork may come a moment after its title: keep the old one this long.
const ART_GRACE: f64 = 1.5;
const COVER_FADE: f32 = 0.45;
const BACKDROP_FADE: f32 = 0.7;
/// How much of the card shows behind the see-through lyrics under the mouse.
const SEE_THROUGH_HOVER: f32 = 0.32;
/// Time between frames while something moves (60 a second).
const FRAME: Duration = Duration::from_micros(16_667);
/// The shortest time between two frames, whatever asks for them.
const MIN_FRAME_GAP: Duration = Duration::from_millis(15);

const APP_NAME: &str = "Music Overlayer";
const APP_AUTHOR: &str = "ITX";
const APP_AUTHOR_URL: &str = "https://discord.com/users/666320003607429170";

pub fn is_demo() -> bool {
    demo::enabled()
}

pub fn run() -> eframe::Result {
    let settings = settings::load();
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title(TITLE)
            .with_inner_size([WIN_W, WIN_H])
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_maximize_button(false)
            .with_minimize_button(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_active(false)
            .with_drag_and_drop(false),
        renderer: eframe::Renderer::Glow,
        centered: false,
        ..Default::default()
    };
    eframe::run_native(TITLE, options, Box::new(move |cc| Ok(Box::new(App::new(cc, settings)))))
}

/// Where the track, its artwork and lyrics come from: Windows' media sessions, or the demo.
enum Source {
    Live { media: Media, lyrics: Lyrics, levels: Levels, music_eq: MusicEq, apo: Apo },
    Demo(demo::Demo),
}

/// The lyrics for what's playing, as the UI needs them.
#[derive(Clone)]
enum Lyr {
    Off,
    Loading,
    Ready(Arc<LyricsResult>),
}

impl Source {
    fn snapshot(&self) -> MediaSnapshot {
        match self {
            Source::Live { media, .. } => media.snapshot(),
            Source::Demo(demo) => demo.snapshot(),
        }
    }

    fn set_players(&self, players: &PlayerFilter) {
        if let Source::Live { media, .. } = self {
            media.set_filter(players.clone());
        }
    }

    fn send(&self, command: MediaCommand) {
        match self {
            Source::Live { media, .. } => media.send(command),
            Source::Demo(demo) => demo.send(command),
        }
    }

    fn lyrics(&self, track: &Track) -> Lyr {
        match self {
            Source::Live { lyrics, .. } => {
                let query = LyricsQuery {
                    title: track.title.clone(),
                    artist: track.artist.clone(),
                    album: track.album.clone(),
                    duration_s: (track.duration_ms / 1000.0).round().max(0.0) as u32,
                };
                match lyrics.get(&query) {
                    LyricsState::Loading => Lyr::Loading,
                    LyricsState::Ready(result) => Lyr::Ready(result),
                }
            }
            Source::Demo(demo) => demo.lyrics(&track.title).map_or(Lyr::Loading, Lyr::Ready),
        }
    }

    /// How fast the lyrics run against the song: the beat heard, the original song's tempo and
    /// the lengths say whether it's a sped up or slowed edit.
    fn speed(&self, result: &LyricsResult, duration_ms: f64, beat: Option<f64>) -> f64 {
        lyrics::lyrics_speed_with_beat(result, duration_ms, beat).0
    }

    /// The music's levels in `count` bands (0..=1, smoothed, lows first).
    fn bars(&self, count: usize) -> Vec<f32> {
        match self {
            Source::Live { levels, .. } => levels.bars(count),
            Source::Demo(demo) => demo.bars(count),
        }
    }

    fn set_wanted(&self, bars: bool, beat: bool) {
        match self {
            Source::Live { levels, .. } => levels.set_wanted(bars, beat),
            Source::Demo(demo) => demo.want_beat(beat),
        }
    }

    fn set_pulse_wanted(&self, wanted: bool) {
        if let Source::Live { levels, .. } = self {
            levels.set_pulse_wanted(wanted);
        }
    }

    fn set_bass_lift(&self, lift: f32) {
        if let Source::Live { levels, .. } = self {
            levels.set_bass_lift(lift);
        }
    }

    /// When the last beat was heard, and its strength.
    fn pulse(&self) -> Option<(Instant, f32)> {
        match self {
            Source::Live { levels, .. } => levels.pulse(),
            Source::Demo(demo) => demo.pulse(),
        }
    }

    fn beat(&self) -> Option<f64> {
        match self {
            Source::Live { levels, .. } => levels.beat(),
            Source::Demo(demo) => demo.beat(),
        }
    }

    fn reset_beat(&self) {
        match self {
            Source::Live { levels, .. } => levels.reset_beat(),
            Source::Demo(demo) => demo.reset_beat(),
        }
    }

    /// The player's level in the volume mixer, None when it has no sound session.
    fn volume(&self, app_id: &str) -> Option<f32> {
        match self {
            Source::Live { music_eq, .. } => music_eq.volume(app_id),
            Source::Demo(demo) => (app_id == "Demo.exe").then(|| demo.volume()),
        }
    }

    fn set_volume(&self, app_id: &str, level: f32) {
        match self {
            Source::Live { music_eq, .. } => music_eq.set_volume(app_id, level),
            Source::Demo(demo) => demo.set_volume(level),
        }
    }

    /// The apps that can be equalized, while `want_apps` is on.
    fn audio_apps(&self, settings: &Settings) -> Arc<Vec<AudioApp>> {
        match self {
            Source::Live { music_eq, .. } => music_eq.apps(),
            Source::Demo(demo) => demo.apps(&settings.eq),
        }
    }

    fn want_apps(&self, wanted: bool) {
        if let Source::Live { music_eq, .. } = self {
            music_eq.want_apps(wanted);
        }
    }

    /// An app's level in the mixer (`AudioApp::id`).
    fn set_app_volume(&self, id: &str, level: f32) {
        match self {
            Source::Live { music_eq, .. } => music_eq.set_volume(id, level),
            Source::Demo(demo) => demo.set_app_volume(id, level),
        }
    }

    fn set_app_muted(&self, id: &str, muted: bool) {
        match self {
            Source::Live { music_eq, .. } => music_eq.set_muted(id, muted),
            Source::Demo(demo) => demo.set_app_muted(id, muted),
        }
    }

    fn music_eq_status(&self, settings: &Settings) -> MusicEqStatus {
        match self {
            Source::Live { music_eq, .. } => music_eq.status(),
            Source::Demo(demo) => demo.music_eq_status(settings.eq.enabled),
        }
    }

    fn apo_status(&self) -> ApoStatus {
        match self {
            Source::Live { apo, .. } => apo.status(),
            Source::Demo(demo) => demo.apo_status(),
        }
    }

    fn apply_eq(&self, eq: &EqSettings) {
        if let Source::Live { apo, .. } = self {
            apo.apply(eq);
        }
    }

    fn install_cable(&self) {
        match self {
            Source::Live { music_eq, .. } => music_eq.install_cable(),
            Source::Demo(demo) => demo.install(),
        }
    }

    fn install_apo(&self) {
        match self {
            Source::Live { apo, .. } => apo.install(),
            Source::Demo(demo) => demo.install(),
        }
    }

    fn open_apo_editor(&self) {
        if let Source::Live { apo, .. } = self {
            apo.open_editor();
        }
    }

    /// Lets the music-only equalizer follow what's shown. True when it changed the settings.
    fn update_audio(&mut self, track: Option<&Track>, settings: &mut Settings) -> bool {
        match self {
            Source::Live { music_eq, .. } => music_eq.update(track, settings),
            Source::Demo(_) => false,
        }
    }

    fn shut_down(&mut self, settings: &mut Settings) {
        if let Source::Live { music_eq, levels, .. } = self {
            levels.set_wanted(false, false);
            levels.set_pulse_wanted(false);
            music_eq.shut_down(settings, SHUT_DOWN_TIMEOUT);
        }
    }

    fn current_line(&self, lines: &[LyricLine], position_ms: f64) -> Option<usize> {
        match self {
            Source::Live { .. } => lyrics::current_line(lines, position_ms),
            Source::Demo(_) => demo::current_line(lines, position_ms),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum View {
    Player,
    Lyrics,
    Eq,
    /// The equalizer in a large window of its own, with every setting further down.
    Big,
}

/// widget.tsx's timers, as the time (egui clock, seconds) each one runs out.
#[derive(Default)]
struct Due {
    expand: Option<f64>,
    collapse: Option<f64>,
    idle: Option<f64>,
    reset_view: Option<f64>,
}

/// A press on the pill or card: a click, or the start of a drag once it moves.
struct Press {
    /// The cursor when pressed, in physical pixels, and the pill's middle from there, in base
    /// points: a drag may end on a screen with another scale.
    cursor: Pos2,
    pill: egui::Vec2,
    dragging: bool,
}

/// What the line under the cover (and by the pill) shows.
struct LyricShown {
    line: Line,
    /// Words being sung (not a status): only those float by the pill.
    synced: bool,
    /// Clicking it opens the big lyrics.
    open: bool,
}

struct Gradients {
    /// The light around the mouse.
    spot: egui::TextureHandle,
    /// The shell's darkening wash, rgba(0,0,0,.12) to rgba(0,0,0,.4).
    shell: TextureHandle,
    /// The artwork's bottom shade, from-black/55 via-black/15 to-transparent.
    cover: TextureHandle,
    /// The placeholder artwork, from-white/16 to-white/4.
    placeholder: TextureHandle,
}

pub struct App {
    source: Source,
    tray: Option<TrayThread>,
    settings: Settings,
    save_due: Option<f64>,
    window: Option<win::Window>,
    hits: win::SharedHits,
    /// Demo only: a view kept open for screenshots.
    pinned: Option<String>,
    /// Demo only: a picture of the overlay to save, and when; then the app quits.
    shot: Option<(std::path::PathBuf, f64)>,
    shot_saved: Arc<std::sync::atomic::AtomicBool>,

    snapshot: MediaSnapshot,
    track: Option<Track>,
    track_key: Option<String>,
    track_changed: f64,
    lyrics: Lyr,
    speed: f64,
    /// Sync nudges per song (ms, positive: sooner), for this run.
    offsets: HashMap<String, f64>,
    current: Option<usize>,

    art: Option<Art>,
    old_art: Option<Art>,
    art_changed: f64,
    art_failed: Option<String>,
    gradients: Gradients,

    /// Hidden from a menu.
    user_hidden: bool,
    /// The app was started again: that shows this one.
    show_asked: Arc<std::sync::atomic::AtomicBool>,
    /// Another copy was started with `--quit`.
    quit_asked: Arc<std::sync::atomic::AtomicBool>,
    /// The window is on screen.
    shown: bool,
    /// One empty frame is drawn before hiding, so showing again doesn't flash the old one.
    hiding: bool,
    appear: Tween,

    expanded: bool,
    view: View,
    lyrics_from_pill: bool,
    /// The card opens downwards (the pill is in the upper half of its screen).
    down: bool,
    /// The window around the pill, and the open card's size.
    place: place::State,
    /// egui's zoom in this frame: the open card's size, 1 for the pill.
    zoom: f32,
    hovered: bool,
    floating_hovered: bool,
    idle: bool,
    due: Due,

    /// The shell's size, corners, and the scale of its details, in base points (see `place`).
    shell_w: Spring,
    shell_h: Spring,
    shell_r: Spring,
    shell_z: Spring,
    /// The shell's middle against the pill's, and its fixed edge (the top if it opens down).
    shell_x: Spring,
    shell_edge: Spring,
    /// 1 while only the logo is there: no surface behind it.
    bare: Tween,
    pill_alpha: Tween,
    card_alpha: Tween,
    idle_alpha: Tween,
    backdrop_alpha: Tween,
    view_t: Tween,
    floating: LineAnim,
    floating_alpha: Tween,
    floating_y: Spring,
    floating_h: Spring,
    floating_scale: Spring,
    card_line: LineAnim,
    card_line_h: Spring,
    card_line_scale: Spring,
    cover_h: Tween,
    fits: FitCache,
    /// Hover/press scale of each button (framer-motion's whileHover / whileTap).
    presses: HashMap<Id, Spring>,
    press: Option<Press>,
    /// The right-click menu.
    menu: menu::State,
    scrub: Option<f32>,
    /// A seek just sent: shown until the player reports it (or a moment passes).
    seek_hold: Option<(f32, f64)>,
    marquee_since: f64,
    marquee_title: String,
    lyrics_view: lyrics_view::State,
    eq_t: Tween,
    eq_view: eq_view::State,
    big_t: Tween,
    big_view: big_view::State,
    settings_view: settings_view::State,
    sharing: settings_view::Sharing,
    /// The card's list of players is open.
    player_list: bool,
    /// A newer version, once it's known, and the question about it while it's asked.
    newer: Option<crate::update::Newer>,
    newer_asked: Option<std::sync::mpsc::Receiver<crate::update::Newer>>,
    logo: logo::State,
    /// When the equalizer settings go to the audio engine (a moment after the last change).
    eq_apply_due: Option<f64>,
    music_status: MusicEqStatus,
    apo_status: ApoStatus,
    volume: volume::State,
    skin: skin::State,
    pill_bars: bars::Bars,
    card_bars: bars::Bars,
    /// The other visualizer, when the settings ask for it instead of the bars.
    visualizer: visualizer::Visualizer,
    /// Where the light around the mouse is, and how bright.
    spot: Pos2,
    spot_alpha: Tween,
    /// Demo only: where that light stays.
    light: Option<Pos2>,
    /// What the levels capture was last asked for (bars, beat).
    levels_wanted: (bool, bool),
    /// How much the overlay reacts to the last beat right now, 0..=1.
    pulse: f32,
    /// The picture set as the background, its latest frame, and how far it has faded in.
    background: Background,
    picture: Option<(egui::TextureHandle, f32)>,
    picture_alpha: Tween,
    /// The file dialog, while it's open, and what the picture is for.
    picking: Option<(settings_view::Picture, std::sync::mpsc::Receiver<String>)>,
    held_shuffle: Option<(bool, f64)>,
    held_repeat: Option<(RepeatMode, f64)>,
    /// The players have been given back their volume and device (on Quit).
    shut_down: bool,
    /// Where the pointer was pressed down on something that isn't for dragging (buttons, sliders).
    no_drag: Vec<Rect>,
    /// egui has been told the pointer left (see raw_input_hook).
    pointer_gone: bool,
    last_frame: Instant,

    // This frame
    now: f64,
    dt: f32,
    moving: bool,
    wake: f64,
    /// The cursor in window points, when the window is known.
    cursor: Option<Pos2>,
    palette: Palette,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, settings: Settings) -> App {
        let ctx = cc.egui_ctx.clone();
        fonts::install(&ctx);
        ctx.set_visuals(egui::Visuals::dark());
        // The zoom is the open card's size.
        ctx.options_mut(|options| options.zoom_with_keyboard = false);
        ctx.global_style_mut(|style| {
            style.interaction.selectable_labels = false;
            style.animation_time = 0.0;
        });
        let repaint = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        let demo = demo::enabled();
        let mut settings = settings;
        if demo {
            demo::preset(&mut settings.eq);
        }
        let source = if demo {
            Source::Demo(demo::Demo::new())
        } else {
            // The capture wakes the UI when a bar moved visibly (at most about 30 times a second).
            let levels = Levels::start(repaint.clone());
            let apo = Apo::new(repaint.clone());
            apo.apply(&settings.eq);
            Source::Live {
                media: Media::start(settings.players.clone(), repaint.clone()),
                lyrics: Lyrics::start(repaint.clone()),
                levels,
                music_eq: MusicEq::start(repaint.clone()),
                apo,
            }
        };
        let show_asked: Arc<std::sync::atomic::AtomicBool> = Arc::default();
        crate::instance::INSTANCE.watch({
            let (asked, repaint) = (show_asked.clone(), repaint.clone());
            move || {
                asked.store(true, std::sync::atomic::Ordering::Relaxed);
                repaint();
            }
        });
        let quit_asked: Arc<std::sync::atomic::AtomicBool> = Arc::default();
        if !demo::enabled() {
            let (asked, repaint) = (quit_asked.clone(), repaint.clone());
            crate::instance::watch_quit(move || {
                asked.store(true, std::sync::atomic::Ordering::Relaxed);
                repaint();
            });
        }
        let background = Background::start(&settings.background, look_of(&settings), repaint.clone());
        // The demo has no tray icon: stopped from outside, it would leave one behind.
        let tray = if demo::enabled() { None } else { TrayThread::start(&settings, repaint.clone()) };
        let hits = win::SharedHits::default();
        let window = win::Window::find_own(TITLE);
        let gradients = Gradients {
            shell: art::gradient_texture(&ctx, "shell-wash", &[(0.0, paint::black(0.12)), (1.0, paint::black(0.4))]),
            cover: art::gradient_texture(&ctx, "cover-shade", &[(0.0, Color32::TRANSPARENT), (0.5, paint::black(0.15)), (1.0, paint::black(0.55))]),
            spot: spotlight::texture(&ctx),
            placeholder: art::gradient_texture(&ctx, "placeholder", &[(0.0, white(0.16)), (1.0, white(0.04))]),
        };
        let idle_delay = settings.idle_delay_ms as f64 / 1000.0;
        let logo = logo::State::new(&settings, repaint.clone());
        let skin = skin::State::new(&ctx, settings.skin);
        let mut app = App {
            source,
            tray,
            settings,
            save_due: None,
            window,
            hits: hits.clone(),
            pinned: if demo { demo::pinned_view() } else { None },
            shot: if demo { demo::shot() } else { None },
            shot_saved: Arc::default(),
            snapshot: MediaSnapshot::default(),
            track: None,
            track_key: None,
            track_changed: 0.0,
            lyrics: Lyr::Off,
            speed: 1.0,
            offsets: HashMap::new(),
            current: None,
            art: None,
            old_art: None,
            art_changed: -10.0,
            art_failed: None,
            gradients,
            user_hidden: false,
            show_asked,
            quit_asked,
            shown: true,
            hiding: false,
            appear: Tween::new(0.0),
            expanded: false,
            view: View::Player,
            lyrics_from_pill: false,
            down: true,
            place: place::State::new(),
            zoom: 1.0,
            hovered: false,
            floating_hovered: false,
            idle: false,
            due: Due { idle: Some(idle_delay), ..Default::default() },
            shell_w: Spring::new(PILL_W, anim::SHELL),
            shell_h: Spring::new(PILL_H, anim::SHELL),
            shell_r: Spring::new(skin.look.pill, anim::SHELL),
            shell_z: Spring::new(1.0, anim::SHELL),
            shell_x: Spring::new(0.0, anim::SHELL),
            shell_edge: Spring::new(-PILL_H / 2.0, anim::SHELL),
            bare: Tween::new(0.0),
            pill_alpha: Tween::new(1.0),
            card_alpha: Tween::new(0.0),
            idle_alpha: Tween::new(1.0),
            backdrop_alpha: Tween::new(1.0),
            view_t: Tween::new(0.0),
            floating: LineAnim::default(),
            floating_alpha: Tween::new(0.0),
            floating_y: Spring::new(-6.0, anim::SHELL),
            floating_h: line::grow_spring(27.0),
            floating_scale: Spring::new(1.0, anim::BOUNCE),
            card_line: LineAnim::default(),
            card_line_h: line::grow_spring(24.0),
            card_line_scale: Spring::new(1.0, anim::BOUNCE),
            cover_h: Tween::new(172.0),
            fits: FitCache::default(),
            presses: HashMap::new(),
            press: None,
            menu: menu::State::default(),
            scrub: None,
            seek_hold: None,
            marquee_since: 0.0,
            marquee_title: String::new(),
            lyrics_view: lyrics_view::State::default(),
            eq_t: Tween::new(0.0),
            eq_view: eq_view::State::default(),
            big_t: Tween::new(0.0),
            big_view: big_view::State::default(),
            settings_view: settings_view::State::default(),
            sharing: settings_view::Sharing::default(),
            player_list: false,
            newer: None,
            newer_asked: if demo::enabled() {
                None
            } else {
                let ctx = cc.egui_ctx.clone();
                Some(crate::update::watch(move || ctx.request_repaint()))
            },
            logo,
            eq_apply_due: None,
            music_status: MusicEqStatus::default(),
            apo_status: ApoStatus::default(),
            volume: volume::State::default(),
            skin,
            pill_bars: bars::Bars::default(),
            card_bars: bars::Bars::default(),
            visualizer: visualizer::Visualizer::default(),
            spot: Pos2::ZERO,
            light: if demo { demo::light() } else { None },
            spot_alpha: Tween::new(0.0),
            levels_wanted: (false, false),
            pulse: 0.0,
            background,
            picture: None,
            picture_alpha: Tween::new(0.0),
            picking: None,
            held_shuffle: None,
            held_repeat: None,
            shut_down: false,
            no_drag: Vec::new(),
            pointer_gone: false,
            last_frame: Instant::now(),
            now: 0.0,
            dt: 0.0,
            moving: false,
            wake: f64::INFINITY,
            cursor: None,
            palette: Palette::default(),
        };
        if let Some(window) = app.window {
            window.drop_shadow_line();
            window.apply_style(true);
            app.size_initially(window);
            app.place_initially(window);
            win::watch_cursor(window, hits, repaint);
        }
        app
    }

    /// How long the pill waits before it fades, in seconds.
    fn idle_delay(&self) -> f64 {
        self.settings.idle_delay_ms as f64 / 1000.0
    }

    fn settings_changed(&mut self) {
        self.save_due = Some(self.now + SAVE_DELAY);
        if let Some(tray) = &self.tray {
            tray.update(&self.settings, &self.snapshot.seen);
        }
    }

    /// Changes settings, and tells the parts that keep some of them to themselves.
    fn change_settings(&mut self, change: impl FnOnce(&mut Settings)) {
        let before = self.settings.clone();
        change(&mut self.settings);
        let after = &self.settings;
        if *after == before {
            return;
        }
        if after.background != before.background {
            self.background.set_source(&after.background);
        }
        self.background.set_look(look_of(after));
        if after.players != before.players {
            self.source.set_players(&after.players);
        }
        if after.eq != before.eq {
            self.eq_changed();
        } else {
            self.settings_changed();
        }
        self.moving = true;
    }

    fn players_changed(&mut self) {
        self.source.set_players(&self.settings.players);
        self.settings_changed();
    }

    /// The equalizer settings changed: saved later, and sent to the audio engine in a moment.
    fn eq_changed(&mut self) {
        self.settings_changed();
        if self.eq_apply_due.is_none() {
            self.eq_apply_due = Some(self.now + EQ_APPLY_DELAY);
        }
    }

    // --- frame bookkeeping ---------------------------------------------------------------

    /// Ask for another frame within `seconds`.
    fn wake_in(&mut self, seconds: f64) {
        self.wake = self.wake.min(seconds.max(0.0));
    }

    fn spring(&mut self, id: &str, target: f32, params: (f32, f32, f32)) -> f32 {
        let dt = self.dt;
        let spring = self.presses.entry(Id::unique(id)).or_insert_with(|| Spring::new(target, params));
        if spring.step(target, dt) {
            self.moving = true;
        }
        spring.value
    }

    fn tween_moving(&mut self, tweens: &[Tween]) {
        let now = self.now;
        if tweens.iter().any(|t| t.moving(now)) {
            self.moving = true;
        }
    }

    // --- state ---------------------------------------------------------------------------

    fn open(&mut self, view: Option<View>) {
        self.due.expand = None;
        self.due.collapse = None;
        self.due.idle = None;
        self.due.reset_view = None;
        self.expanded = true;
        self.idle = false;
        if let Some(view) = view {
            self.view = view;
        }
    }

    fn close(&mut self) {
        self.finish_editing(true);
        self.due.expand = None;
        self.due.collapse = None;
        self.expanded = false;
        self.due.reset_view = Some(self.now + RESET_VIEW_DELAY);
        self.due.idle = Some(self.now + self.idle_delay());
    }

    /// The big lyrics: closing them goes back to where they were opened from (the pill's
    /// floating line folds the card away again, the card's line goes back to the player).
    fn open_lyrics(&mut self, from_pill: bool) {
        self.lyrics_from_pill = from_pill;
        if from_pill {
            self.open(Some(View::Lyrics));
        } else {
            self.view = View::Lyrics;
        }
    }

    fn close_lyrics(&mut self) {
        if self.lyrics_from_pill {
            self.close();
        } else {
            self.view = View::Player;
        }
    }

    /// Every setting: the big view, scrolled down to them.
    fn open_settings(&mut self) {
        self.user_hidden = false;
        self.open(Some(View::Big));
        self.big_view.show_settings();
    }

    /// Folds into the logo, or into the pill, from now on.
    fn set_folded(&mut self, folded: Folded) {
        self.settings.folded = folded;
        self.settings_changed();
        // The logo may have been closer to the screen's edge than the pill fits.
        if folded == Folded::Pill {
            self.settle();
        }
        self.moving = true;
    }

    fn on_enter(&mut self) {
        self.hovered = true;
        self.due.collapse = None;
        self.due.idle = None;
        self.idle = false;
        // The logo only opens with a click: it's small, and easily brushed past.
        if !self.expanded && !self.press.as_ref().is_some_and(|p| p.dragging) && self.settings.folded == Folded::Pill {
            self.due.expand = Some(self.now + HOVER_DELAY);
        }
    }

    fn on_leave(&mut self) {
        self.hovered = false;
        self.due.expand = None;
        if self.expanded {
            // The big lyrics stay until they're closed, and so does a preset name being typed.
            if !matches!(self.view, View::Lyrics | View::Big) && self.eq_view.editing.is_none() {
                // Back from the big view, the card may well open away from the cursor.
                let patient = self.view == View::Eq || self.big_view.just_left(self.now);
                let mut delay = if patient { COLLAPSE_DELAY_EQ } else { COLLAPSE_DELAY };
                if self.since_grab() < 0.5 {
                    delay = delay.max(COLLAPSE_DELAY_GRAB);
                }
                self.due.collapse = Some(self.now + delay);
            }
        } else {
            self.due.idle = Some(self.now + self.idle_delay());
        }
    }

    fn run_timers(&mut self) {
        let now = self.now;
        let fired = |due: &mut Option<f64>| {
            if due.is_some_and(|t| now >= t) {
                *due = None;
                true
            } else {
                false
            }
        };
        if fired(&mut self.due.expand) {
            self.open(None);
        }
        if fired(&mut self.due.collapse) {
            self.close();
        }
        if fired(&mut self.due.reset_view) {
            self.view = View::Player;
        }
        if fired(&mut self.due.idle) && !self.hovered && !self.expanded && !self.floating_hovered {
            self.idle = true;
        }
        for due in [self.due.expand, self.due.collapse, self.due.idle, self.due.reset_view].into_iter().flatten() {
            self.wake_in(due - now);
        }
    }

    /// The track, its artwork and lyrics, from this frame's snapshot.
    fn update_track(&mut self, ctx: &egui::Context) {
        self.track = self.snapshot.track.clone();
        let key = self.track.as_ref().map(|t| t.key.clone());
        if key != self.track_key {
            self.track_key = key;
            self.track_changed = self.now;
            // A new song: its beat is measured afresh.
            self.source.reset_beat();
            // A new song wakes the faded pill for a moment.
            if self.track_key.is_some() && !self.hovered && !self.expanded {
                self.idle = false;
                self.due.idle = Some(self.now + WAKE_ON_TRACK_CHANGE);
            }
        }

        if let Some(cover) = self.snapshot.cover.clone()
            && Some(&cover.key) == self.track_key.as_ref()
            && self.art.as_ref().is_none_or(|a| a.key != cover.key)
            && self.art_failed.as_ref() != Some(&cover.key)
        {
            match Art::decode(ctx, &cover.key, &cover.bytes) {
                Some(art) => {
                    self.old_art = self.art.replace(art);
                    self.art_changed = self.now;
                }
                None => self.art_failed = Some(cover.key.clone()),
            }
        }
        if self.art.as_ref().is_some_and(|a| Some(&a.key) != self.track_key.as_ref()) {
            let left = self.track_changed + ART_GRACE - self.now;
            if left < 0.0 {
                self.old_art = self.art.take();
                self.art_changed = self.now;
            } else {
                self.wake_in(left + 0.01);
            }
        }
        if self.now - self.art_changed < BACKDROP_FADE as f64 {
            self.moving = true;
        } else {
            self.old_art = None;
        }
        self.palette = self.art.as_ref().map_or_else(Palette::default, |a| a.palette);

        let empty = self.track.as_ref().is_none_or(|t| t.title.is_empty() && t.artist.is_empty());
        self.lyrics = match &self.track {
            Some(track) if self.settings.lyrics && !empty => self.source.lyrics(track),
            _ => Lyr::Off,
        };
        let beat = if self.beat_needed() { self.source.beat() } else { None };
        if self.beat_needed() && beat.is_none() {
            self.wake_in(BEAT_POLL);
        }
        self.speed = match (&self.lyrics, &self.track) {
            (Lyr::Ready(result), Some(track)) => self.source.speed(result, track.duration_ms, beat),
            _ => 1.0,
        };
        self.current = match (&self.lyrics, &self.track) {
            (Lyr::Ready(result), Some(track)) if result.status == LyricsStatus::Found && result.synced => {
                self.source.current_line(&result.lines, self.lyrics_position(track))
            }
            _ => None,
        };
        if !self.settings.lyrics && self.view == View::Lyrics {
            self.close_lyrics();
        }
    }

    /// The beat is measured as widget.tsx's useTempoMatch does: for synced lyrics while the song
    /// plays, and only when there's an original tempo to compare it with.
    fn beat_needed(&self) -> bool {
        let playing = self.track.as_ref().is_some_and(|t| t.playing);
        playing && matches!(&self.lyrics, Lyr::Ready(r) if r.status == LyricsStatus::Found && r.synced && r.bpm.is_some())
    }

    /// Tells the levels capture what's needed, only when that changes.
    fn want_levels(&mut self, bars: bool, beat: bool) {
        if self.levels_wanted != (bars, beat) {
            self.levels_wanted = (bars, beat);
            self.source.set_wanted(bars, beat);
        }
    }

    /// Steps both sets of bars: active ones follow the music, others sink to rest.
    fn step_bars(&mut self) {
        let playing = self.track.as_ref().is_some_and(|t| t.playing);
        let empty = self.track.as_ref().is_none_or(|t| t.title.is_empty() && t.artist.is_empty());
        let on = self.settings.visualizer && playing;
        // The logo only moves with them while it reacts to the music at all.
        let pill = on && !self.expanded && (!self.is_logo() || self.settings.beat_reaction);
        let card = on && self.expanded && self.view == View::Player && !empty;
        let beat = self.beat_needed();
        self.want_levels(pill || card, beat);
        let dt = self.dt;
        let pill_levels = pill.then(|| self.source.bars(bars::PILL));
        let card_levels = card.then(|| self.source.bars(bars::CARD));
        let pill_moving = self.pill_bars.step(bars::PILL, pill_levels.as_deref(), dt);
        let card_moving = self.card_bars.step(bars::CARD, card_levels.as_deref(), dt);
        // Live bars are woken by the capture itself, only when they visibly move; the demo's
        // pretend levels need a clock. Bars sinking to rest always do.
        let demo = matches!(self.source, Source::Demo(_));
        let settling = (pill_moving && !pill) || (card_moving && !card);
        if settling || (demo && (pill || card)) {
            self.wake_in(1.0 / bars::FPS);
        }
    }

    /// Steps the other visualizer: it follows the music, or sinks to rest.
    fn step_visualizer(&mut self) {
        let playing = self.track.as_ref().is_some_and(|t| t.playing);
        let empty = self.track.as_ref().is_none_or(|t| t.title.is_empty() && t.artist.is_empty());
        let in_view = if self.is_logo() { self.settings.beat_reaction } else { !self.expanded || self.view == View::Player };
        let on = self.settings.visualizer && playing && !empty && in_view;
        let beat = self.beat_needed();
        self.want_levels(on, beat);
        let levels = on.then(|| self.source.bars(visualizer::BANDS));
        let moving = self.visualizer.step(levels.as_deref(), self.dt);
        // The capture itself asks for a frame when the levels visibly move; the demo's pretend
        // ones need a clock. Coming out and sinking to rest always do.
        let demo = matches!(self.source, Source::Demo(_));
        if moving || (demo && on) {
            self.wake_in(1.0 / visualizer::FPS);
        }
    }

    /// Reacts to the music's beats: full at the beat, gone before long.
    fn step_pulse(&mut self) {
        let on = self.settings.beat_reaction && self.track.as_ref().is_some_and(|t| t.playing);
        self.source.set_pulse_wanted(on);
        if on {
            // What's heard has gone through the equalizer, which may have raised the bass.
            let eq = &self.settings.eq;
            let heard = match eq.target {
                EqTarget::Music | EqTarget::Apps => self.music_status.active.is_some(),
                EqTarget::Device => self.apo_status.connected,
            };
            self.source.set_bass_lift(if eq.enabled && heard { crate::eq::bass_lift(&eq.gains) } else { 1.0 });
        }
        let left = on.then(|| self.source.pulse()).flatten().map_or(0.0, |(at, strength)| pulse_after(at.elapsed(), strength));
        // Up within a frame or two rather than in one jump, then down with the beat.
        let up = (left - self.pulse).max(0.0) * (1.0 - (-self.dt / BEAT_ATTACK_S).exp());
        self.pulse = if left > self.pulse { self.pulse + up } else { left };
        if self.pulse > 0.0 || left > 0.0 {
            self.moving = true;
        } else if on && matches!(self.source, Source::Demo(_)) {
            self.wake_in(1.0 / bars::FPS);
        }
    }

    /// Takes the background's newest frame, and fades it in or out.
    fn step_background(&mut self, ctx: &egui::Context) {
        let playing = self.track.as_ref().is_some_and(|t| t.playing);
        self.background.set_moving(playing || self.menu.shows_background());
        if let Some(frame) = self.background.take_frame() {
            let aspect = frame.resolution()[0] as f32 / frame.resolution()[1].max(1) as f32;
            match &mut self.picture {
                Some((texture, old)) => {
                    texture.set(frame, egui::TextureOptions::LINEAR);
                    *old = aspect;
                }
                None => self.picture = Some((ctx.load_texture("background", frame, egui::TextureOptions::LINEAR), aspect)),
            }
        }
        let wanted = match self.background.status() {
            Status::Ready => 1.0,
            // The old picture stays until the new one is there.
            Status::Loading => self.picture_alpha.target(),
            Status::None | Status::Failed(_) => 0.0,
        };
        let shown = if self.picture.is_some() { wanted } else { 0.0 };
        self.picture_alpha.set(shown, self.now, 0.35, 0.0, anim::ease_out);
        self.tween_moving(&[self.picture_alpha]);
        if shown == 0.0 && self.picture_alpha.value(self.now) <= 0.001 && !matches!(self.background.status(), Status::Loading) {
            self.picture = None;
        }
        if self.settings.background_tints
            && self.picture.is_some()
            && let Some(palette) = self.background.palette()
        {
            self.palette = self.palette.mix(palette, self.picture_alpha.value(self.now));
        }
    }


    /// Another picture as the background (a link or a path), or none.
    fn set_background(&mut self, source: &str) {
        self.settings.background = crate::background::tidy(source);
        self.background.set_source(&self.settings.background);
        self.settings_changed();
        self.moving = true;
    }

    /// The background picture over this box, darkened as set.
    fn draw_picture(&self, p: &egui::Painter, rect: Rect, radius: f32, alpha: f32) {
        let Some((texture, aspect)) = &self.picture else { return };
        let uv = paint::cover_uv(*aspect, rect);
        let uv = Rect::from_center_size(uv.center(), uv.size() / self.settings.background_zoom);
        paint::image(p, rect, radius, texture.id(), uv, white(alpha));
        p.rect_filled(rect, radius, paint::black(self.settings.background_dim * alpha));
    }

    fn offset(&self) -> f64 {
        self.track_key.as_ref().and_then(|k| self.offsets.get(k)).copied().unwrap_or(0.0)
    }

    /// The song's position as the lyrics see it: at the lyrics' speed, moved by the nudge.
    fn lyrics_position(&self, track: &Track) -> f64 {
        (track.position_now() + self.offset()) * self.speed
    }

    /// Books a frame for when the sung line changes next.
    fn wake_for_next_line(&mut self) {
        let (Lyr::Ready(result), Some(track)) = (&self.lyrics, &self.track) else { return };
        if !track.playing || !result.synced || result.status != LyricsStatus::Found {
            return;
        }
        let next = self.current.map_or(0, |i| i + 1);
        let Some(next_line) = result.lines.get(next) else { return };
        let rate = (track.rate.max(0.01) * self.speed).max(0.01);
        let position = self.lyrics_position(track);
        // When the next line starts (the lyrics module may show it a little early): searched
        // over the time from now to its written start.
        let horizon = ((next_line.time_ms - position) / rate / 1000.0).max(0.0) + 0.002;
        let at = |seconds: f64| self.source.current_line(&result.lines, position + seconds * 1000.0 * rate);
        let (mut lo, mut hi) = (0.0, horizon);
        if at(hi) == self.current {
            self.wake_in(hi);
            return;
        }
        for _ in 0..12 {
            let mid = (lo + hi) / 2.0;
            if at(mid) == self.current { lo = mid } else { hi = mid }
        }
        self.wake_in(hi);
    }

    /// widget.tsx lyricLine: the one line to show, or None.
    fn lyric_shown(&self) -> Option<LyricShown> {
        let track_key = self.track_key.as_deref().unwrap_or("");
        let status = |key: &str, text: &str| LyricShown {
            line: Line { key: format!("{track_key}:{key}"), text: text.into(), faint: true },
            synced: false,
            open: false,
        };
        match &self.lyrics {
            Lyr::Off => None,
            Lyr::Loading => Some(status("loading", "· · ·")),
            Lyr::Ready(result) => match result.status {
                LyricsStatus::Instrumental => Some(status("instrumental", "♪  Instrumental")),
                LyricsStatus::Found if !result.synced => Some(LyricShown { open: true, ..status("plain", "Show lyrics") }),
                LyricsStatus::Found => {
                    let text = self.current.and_then(|i| result.lines.get(i)).map_or("", |l| l.text.as_str());
                    let index = self.current.map_or(-1, |i| i as i64);
                    Some(LyricShown {
                        line: Line { key: format!("{track_key}:{index}"), text: if text.is_empty() { "♪".into() } else { text.into() }, faint: text.is_empty() },
                        synced: true,
                        open: true,
                    })
                }
                LyricsStatus::None | LyricsStatus::Error => None,
            },
        }
    }

    // --- tray and visibility -------------------------------------------------------------

    fn apply_tray(&mut self, ctx: &egui::Context) {
        let actions = self.tray.as_ref().map(|t| t.poll()).unwrap_or_default();
        for action in actions {
            self.apply_action(action, ctx);
        }
    }

    /// What was picked in the tray's menu or the overlay's own.
    fn apply_action(&mut self, action: TrayAction, ctx: &egui::Context) {
        match action {
            TrayAction::ShowHide => self.user_hidden = !self.user_hidden,
            TrayAction::ToggleLyrics => {
                self.settings.lyrics = !self.settings.lyrics;
                self.settings_changed();
            }
            TrayAction::SetLyricsSize(size) => {
                self.settings.lyrics_size = size;
                self.settings_changed();
            }
            TrayAction::ToggleSeeThrough => {
                self.settings.lyrics_see_through = !self.settings.lyrics_see_through;
                self.settings_changed();
            }
            TrayAction::ToggleVisualizer => {
                self.settings.visualizer = !self.settings.visualizer;
                self.settings_changed();
            }
            TrayAction::ToggleBeatReaction => {
                self.settings.beat_reaction = !self.settings.beat_reaction;
                self.settings_changed();
            }
            TrayAction::ToggleEq => {
                self.settings.eq.enabled = !self.settings.eq.enabled;
                self.eq_changed();
            }
            TrayAction::SetEqTarget(target) => {
                self.settings.eq.target = target;
                self.eq_changed();
            }
            TrayAction::OpenEq => {
                self.user_hidden = false;
                self.open(Some(View::Eq));
            }
            TrayAction::TogglePlayer(id) => {
                if let Some(player) = self.snapshot.seen.iter().find(|player| player.id == id) {
                    self.settings.players.toggle(&player.id, player.kind);
                }
                self.players_changed();
            }
            TrayAction::ToggleBrowsers => {
                self.settings.players.browsers = !self.settings.players.browsers;
                self.players_changed();
            }
            TrayAction::ResetPosition => {
                self.settings.window_x = None;
                self.settings.window_y = None;
                if let Some(window) = self.window {
                    self.place_initially(window);
                }
                self.settings_changed();
            }
            TrayAction::Restart => {
                self.quit(ctx, "restart from the menu");
                // Only now: everything has been given back, and saved for the new one to read.
                if let Err(err) = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg(crate::instance::RESTARTED).spawn()) {
                    crate::log::log("app", &format!("couldn't start again: {err}"));
                }
            }
            TrayAction::Quit => self.quit(ctx, "quit from the menu"),
        }
        ctx.request_repaint();
    }

    fn quit(&mut self, ctx: &egui::Context, why: &str) {
        crate::log::log("app", why);
        self.quit_audio();
        self.save_now();
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    /// Gives every player back its volume and device before the app goes, and sends the last
    /// equalizer change if one is waiting.
    fn quit_audio(&mut self) {
        if self.eq_apply_due.take().is_some() {
            self.source.apply_eq(&self.settings.eq);
        }
        if self.shut_down {
            return;
        }
        self.shut_down = true;
        if let Source::Live { .. } = self.source {
            crate::log::log("app", "giving players back their volume and device");
            self.source.shut_down(&mut self.settings);
            crate::log::log(
                "app",
                &format!("given back; still owed: routed {:?}, turned down {:?}", self.settings.routed_apps, self.settings.whispering),
            );
            // It gives players back their volume and device, and forgets them in the settings.
            self.save_due = Some(self.now);
        }
    }

    fn save_now(&mut self) {
        if self.save_due.take().is_some() {
            settings::save(&self.settings);
        }
    }

    /// Shown unless it's hidden from a menu, also when nothing plays (the pill says so then).
    fn update_visibility(&mut self, ctx: &egui::Context) {
        let Some(window) = self.window else { return };
        let want = !self.user_hidden;
        if self.hiding {
            // The empty frame has been drawn: now hide.
            self.hiding = false;
            window.show(false);
            self.shown = false;
            self.hits.lock().unwrap_or_else(|e| e.into_inner()).visible = false;
        }
        if want && !self.shown {
            window.show(true);
            window.apply_style(true);
            self.shown = true;
            self.appear.snap(0.0);
            ctx.request_repaint();
        } else if !want && self.shown && window.is_visible() {
            self.hiding = true;
            ctx.request_repaint();
        }
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.lift_veil(frame.gl());
        self.now = ctx.input(|i| i.time);
        let seen = std::mem::replace(&mut self.snapshot, self.source.snapshot()).seen;
        if seen != self.snapshot.seen
            && let Some(tray) = &self.tray
        {
            tray.update(&self.settings, &self.snapshot.seen);
        }
        self.apply_tray(ctx);
        if self.quit_asked.swap(false, std::sync::atomic::Ordering::Relaxed) {
            self.quit(ctx, "asked to quit by another copy");
            return;
        }
        if self.show_asked.swap(false, std::sync::atomic::Ordering::Relaxed) {
            crate::log::log("app", "started again: showing");
            self.user_hidden = false;
        }
        match self.picking.as_ref().map(|(picture, picking)| (*picture, picking.try_recv())) {
            Some((picture, Ok(path))) => {
                self.picking = None;
                self.set_picture(picture, &path);
            }
            Some((_, Err(std::sync::mpsc::TryRecvError::Disconnected))) => self.picking = None,
            _ => {}
        }
        self.poll_sharing();
        crate::sound::set_on(self.settings.sounds && !demo::enabled());
        if let Some(newer) = self.newer_asked.as_ref().and_then(|asked| asked.try_recv().ok()) {
            self.newer_asked = None;
            if self.settings.announced_version != newer.version {
                crate::sound::play(crate::sound::Sound::Update);
                let version = newer.version.clone();
                self.change_settings(move |s| s.announced_version = version);
            }
            crate::log::log("update", &format!("version {} is out", newer.version));
            self.newer = Some(newer);
            self.moving = true;
        }
        self.menu.meter.tick();
        if self.shot_saved.load(std::sync::atomic::Ordering::Relaxed) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        self.update_visibility(ctx);
        if !self.shut_down {
            let track = self.snapshot.track.clone();
            let owed = (self.settings.routed_apps.clone(), self.settings.whispering.len());
            if self.source.update_audio(track.as_ref(), &mut self.settings) {
                self.settings_changed();
                // An app sent to the cable or turned down is saved at once: a crash right after
                // must not leave it there unrecorded.
                if owed != (self.settings.routed_apps.clone(), self.settings.whispering.len()) {
                    self.save_due = Some(self.now);
                }
            }
        }
        if let Some(due) = self.eq_apply_due {
            if self.now >= due {
                self.eq_apply_due = None;
                self.source.apply_eq(&self.settings.eq);
            } else {
                ctx.request_repaint_after(Duration::from_secs_f64(due - self.now));
            }
        }
        if let Some(due) = self.save_due {
            if self.now >= due {
                self.save_now();
            } else {
                ctx.request_repaint_after(Duration::from_secs_f64(due - self.now));
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.now = ctx.input(|i| i.time);
        self.dt = ctx.input(|i| i.stable_dt).clamp(0.0, 0.05);
        self.zoom = ctx.zoom_factor();
        self.moving = false;
        self.wake = f64::INFINITY;
        if self.hiding || !self.shown {
            // Nothing on screen: no bars to feed (the levels capture stops).
            self.want_levels(false, false);
            self.source.set_pulse_wanted(false);
            self.background.set_moving(false);
            self.step_logo_picture(false);
            self.finish_typing(true);
            self.leave_settings();
            self.source.want_apps(false);
            self.menu.vanish();
            self.publish_hits(&ctx, &[]);
            return;
        }
        self.music_status = self.source.music_eq_status(&self.settings);
        self.apo_status = self.source.apo_status();
        self.update_track(&ctx);
        self.apply_pinned_view();
        self.source.want_apps(self.expanded && matches!(self.view, View::Eq | View::Big));
        self.fit_window(&ctx, frame.gl());
        let ppp = ctx.pixels_per_point();
        self.cursor = self.window.map(|w| {
            let r = w.rect();
            let c = self.pointer();
            pos2((c.x - r.left as f32) / ppp, (c.y - r.top as f32) / ppp)
        });
        if self.settings.new_visualizer {
            self.step_visualizer();
        } else {
            self.step_bars();
        }
        self.step_pulse();
        self.step_background(&ctx);
        self.step_logo_picture(true);
        // egui's own idea of the window is a frame old after a change to it.
        let painter = ui.painter().with_clip_rect(self.window_box() / self.zoom);
        self.check_menu();
        let menu_was_open = self.menu.is_open();
        if menu_was_open {
            // Nothing under the menu is hovered.
            self.cursor = None;
        }
        self.step_skin();
        let mut hit_rects = self.draw(ui, &painter);
        if self.menu.visible(self.now) {
            self.palette = self.skin.own_palette();
            let menu = self.menu_layer(ui);
            // Its place is in base points, the others' are in points.
            hit_rects.extend(self.draw_menu(&menu, menu.painter()).map(|rect| rect / self.zoom));
            self.sharpen(&menu);
        }
        self.handle_press(&ctx, menu_was_open);
        self.publish_hits(&ctx, &hit_rects);
        self.take_shot(&ctx);
        self.note_frame();

        self.appear.set(1.0, self.now, 0.25, 0.0, anim::ease_out);
        self.tween_moving(&[self.appear]);
        if self.moving || self.press.as_ref().is_some_and(|p| p.dragging) {
            // Paced by hand: a transparent window's swap doesn't wait for the screen, and
            // asking for the next frame straight away would draw hundreds a second.
            ctx.request_repaint_after(FRAME);
        } else if self.wake.is_finite() {
            ctx.request_repaint_after(Duration::from_secs_f64(self.wake));
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // No more than about 60 frames a second, however fast the mouse reports moves (a
        // transparent window's swap doesn't wait for the screen to pace them). Waited for here, so
        // the frame starts with what's known right before it. Not while the window is veiled.
        let since = self.last_frame.elapsed();
        if since < MIN_FRAME_GAP && !self.veiled() {
            let pause = MIN_FRAME_GAP - since;
            std::thread::sleep(pause);
            raw_input.time = raw_input.time.map(|time| time + pause.as_secs_f64());
        }
        let passed = self.last_frame.elapsed();
        self.last_frame = Instant::now();
        // Once the cursor is off everything drawn, the window may never hear it leave (clicks go
        // through to the apps below): tell egui, so nothing stays hovered.
        // Said once: an input event makes egui draw another frame.
        let interactive = self.hits.lock().map(|h| h.interactive).unwrap_or(true);
        if !interactive && !self.pointer_gone && !self.pretending() {
            raw_input.events.push(egui::Event::PointerGone);
        }
        self.pointer_gone = !interactive;
        // The first frame after a rest is like any other.
        let dt = if passed < 3 * FRAME { passed } else { FRAME };
        self.step_zoom(ctx, raw_input, dt.as_secs_f32());
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        crate::log::log("app", "window closing");
        self.finish_editing(true);
        self.quit_audio();
        self.save_now();
    }
}

/// Where a right click just ended, if one did. The menu opens when the button comes up, as
/// Windows' own do: opened on the way down, egui would let nothing in it be hovered yet.
fn menu_asked(input: &egui::InputState) -> Option<Pos2> {
    input.pointer.secondary_released().then(|| input.pointer.interact_pos()).flatten()
}

impl App {
    /// Demo only: saves a picture of what's drawn once it's due, then quits.
    fn take_shot(&mut self, ctx: &egui::Context) {
        let Some((path, at)) = self.shot.clone() else { return };
        if self.now < at {
            self.wake_in(at - self.now);
            return;
        }
        self.shot = None;
        let saved = self.shot_saved.clone();
        let wake = ctx.clone();
        ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
            demo::save_shot(&image, &path);
            saved.store(true, std::sync::atomic::Ordering::Relaxed);
            wake.request_repaint();
        })));
        ctx.request_repaint();
    }

    fn apply_pinned_view(&mut self) {
        let Some(view) = self.pinned.clone() else { return };
        let view = match view.split_once("+menu") {
            Some((view, page)) => {
                if self.now > 1.0 && !self.menu.is_open() {
                    self.open_menu((self.shell_rect().center() - vec2(60.0, 160.0)) * self.zoom, self.window.map_or(1.0, |w| w.scale()));
                    self.menu.show_page(page);
                }
                view.to_owned()
            }
            None => view,
        };
        if let Some(page) = view.strip_prefix("menu") {
            if !self.menu.is_open() {
                self.open_menu((self.middle() + vec2(-100.0, 2.0)) * self.zoom, self.window.map_or(1.0, |w| w.scale()));
                self.menu.show_page(page);
            }
            return;
        }
        if view == "logo" {
            self.settings.folded = Folded::Logo;
            return;
        }
        if !self.expanded {
            self.open(None);
            if view == "settings" {
                self.big_view.show_settings();
                self.settings_view.demo_search();
            }
        }
        self.due.collapse = None;
        match view.as_str() {
            "lyrics" | "see-through" => {
                self.view = View::Lyrics;
                self.lyrics_from_pill = true;
                self.settings.lyrics_see_through = view == "see-through";
            }
            "eq" => self.view = View::Eq,
            "big" | "settings" => self.view = View::Big,
            "players" => {
                self.view = View::Player;
                self.player_list = true;
            }
            _ => self.view = View::Player,
        }
    }

    /// Tells the cursor watcher where the drawn parts are.
    fn publish_hits(&mut self, ctx: &egui::Context, rects: &[Rect]) {
        let ppp = ctx.pixels_per_point();
        let holding = ctx.input(|i| i.pointer.any_down());
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        let pixels = |r: Rect| Rect::from_min_max((r.min.to_vec2() * ppp).to_pos2(), (r.max.to_vec2() * ppp).to_pos2());
        hits.rects = rects.iter().copied().map(pixels).collect();
        hits.menu = self.menu.rect().map(|rect| pixels(rect / self.zoom));
        hits.visible = self.shown && !self.hiding;
        hits.holding = holding;
        hits.wants_escape = self.expanded && self.view == View::Big;
    }

    /// A press on the pill or card that isn't on a button: a click opens the card, a drag
    /// moves the window.
    fn handle_press(&mut self, ctx: &egui::Context, menu_was_open: bool) {
        let (pressed, down, origin) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.press_origin()));
        let Some(window) = self.window else { return };
        let beside_menu = |app: &App, at: Pos2| !app.menu.rect().is_some_and(|menu| menu.contains(at * app.zoom));
        // A right click on the pill or card opens the menu there.
        if let Some(at) = ctx.input(menu_asked)
            && self.on_shell(at)
            && beside_menu(self, at)
        {
            self.press = None;
            self.open_menu(at * self.zoom, window.scale());
            return;
        }
        // While it's open, a press beside it only closes it.
        if menu_was_open {
            if ctx.input(|i| i.pointer.any_pressed()) && origin.is_some_and(|at| beside_menu(self, at)) && self.pinned.is_none() {
                self.close_menu();
            }
            return;
        }
        let cursor = self.pointer();
        if pressed
            && let Some(origin) = origin
            && self.on_shell(origin)
            && !self.no_drag.iter().any(|r| r.contains(origin))
        {
            self.press = Some(Press { cursor, pill: (self.pill_on_screen(window) - cursor) / window.scale(), dragging: false });
        }
        let Some(press) = self.press.as_mut() else { return };
        if down {
            let moved = cursor - press.cursor;
            if !press.dragging && moved.length() >= DRAG_THRESHOLD * window.scale() {
                press.dragging = true;
                self.due.expand = None;
            }
            if press.dragging {
                let pill = cursor + press.pill * window.scale();
                self.move_pill_to(window, pill);
            }
            return;
        }
        let dragging = press.dragging;
        self.press = None;
        if dragging {
            self.settle();
        } else if !self.expanded {
            // A plain click on the pill or the logo opens the card straight away.
            self.open(None);
        }
    }

    /// Draws everything for this frame; returns the parts that take the mouse.
    fn draw(&mut self, ui: &Ui, painter: &egui::Painter) -> Vec<Rect> {
        let now = self.now;
        self.no_drag.clear();
        let shown = self.lyric_shown();
        let lyric_scale = self.settings.lyrics_size.scale();
        let see_through = self.settings.lyrics_see_through && self.expanded && self.view == View::Lyrics;

        // Hover: the shell, and the floating line (which wakes the pill but doesn't open it).
        let floating_rect = self.floating_rect(lyric_scale);
        let over_shell = self.cursor.is_some_and(|c| self.on_shell(c)) || self.press.as_ref().is_some_and(|p| p.dragging) || self.grabbing();
        if self.menu.is_open() {
            // The pill or card stays as it was when the menu opened.
        } else if over_shell && !self.hovered {
            self.on_enter();
        } else if !over_shell && self.hovered && self.press.is_none() {
            self.on_leave();
        }
        let floating_visible = self.floating_alpha.target() > 0.0;
        let over_floating = floating_visible && self.cursor.is_some_and(|c| floating_rect.expand(2.0).contains(c));
        if over_floating && !self.floating_hovered {
            self.floating_hovered = true;
            self.due.idle = None;
            self.idle = false;
        } else if !over_floating && self.floating_hovered {
            self.floating_hovered = false;
            if !self.hovered && !self.expanded {
                self.due.idle = Some(now + self.idle_delay());
            }
        }
        self.run_timers();

        // The card's height follows its content (player or lyrics).
        let card_height = match self.view {
            View::Player => self.player_height(painter, shown.as_ref()),
            View::Lyrics => lyrics_view::HEIGHT,
            View::Eq => self.eq_height(painter),
            View::Big => 0.0,
        };
        let moving = self.step_shell(card_height);
        let (e, idle) = (self.expanded, self.idle);
        // With a card of another size, egui's zoom changes while neither can be seen.
        let settled = self.zoom_settled();
        let (pill, card) = (!e && settled, e && settled);
        // Each waits for the other to fade first, unless it's gone already.
        let pill_wait = if pill && self.card_alpha.value(now) > 0.001 { 0.12 } else { 0.0 };
        let card_wait = if card && self.pill_alpha.value(now) > 0.001 { 0.08 } else { 0.0 };
        self.pill_alpha.set(if pill { 1.0 } else { 0.0 }, now, if e { 0.12 } else { 0.22 }, pill_wait, anim::linear);
        self.card_alpha.set(if card { 1.0 } else { 0.0 }, now, if e { 0.26 } else { 0.12 }, card_wait, anim::linear);
        let bare = !e && self.settings.folded == Folded::Logo;
        self.bare.set(if bare { 1.0 } else { 0.0 }, now, 0.2, if bare { 0.08 } else { 0.0 }, anim::ease_out);
        let idle_opacity = self.settings.idle_opacity.clamp(0.2, 1.0);
        self.idle_alpha.set(if idle { idle_opacity } else { 1.0 }, now, if idle { 0.9 } else { 0.25 }, 0.0, anim::ease_out);
        let backdrop = if see_through { if self.hovered { SEE_THROUGH_HOVER } else { 0.0 } } else { 1.0 };
        self.backdrop_alpha.set(backdrop, now, 0.35, 0.0, anim::ease_out);
        let lyrics = self.view == View::Lyrics;
        self.view_t.set(if lyrics { 1.0 } else { 0.0 }, now, if lyrics { 0.24 } else { 0.22 }, 0.0, anim::ease_out);
        let eq = self.view == View::Eq;
        self.eq_t.set(if eq { 1.0 } else { 0.0 }, now, if eq { 0.24 } else { 0.22 }, 0.0, anim::ease_out);
        let big = self.view == View::Big;
        self.big_t.set(if big { 1.0 } else { 0.0 }, now, if big { 0.24 } else { 0.22 }, 0.0, anim::ease_out);
        if !eq && !big {
            self.finish_editing(true);
            self.eq_view.left();
        }
        if !big {
            self.leave_settings();
            if self.big_t.value(now) <= 0.001 {
                self.big_view.left();
            }
        }
        self.tween_moving(&[self.pill_alpha, self.card_alpha, self.idle_alpha, self.backdrop_alpha, self.view_t, self.eq_t, self.big_t, self.bare]);
        self.moving |= moving;

        let mut hits = Vec::new();
        let appear = self.appear.value(now);
        let shell = self.shell_rect();
        let light = if self.light.is_some() { self.light } else { self.cursor.filter(|_| over_shell) };
        if self.settings.spotlight
            && let Some(cursor) = light
        {
            self.spot = cursor;
            self.spot_alpha.set(1.0, now, 0.2, 0.0, anim::ease_out);
        } else {
            self.spot_alpha.set(0.0, now, 0.35, 0.0, anim::ease_out);
        }
        self.tween_moving(&[self.spot_alpha]);
        let surface = 1.0 - self.bare.value(now);
        // On a beat the overlay grows, from its middle. The floating lyrics stay as they are, the
        // logo has its own way of reacting, and a card being resized stays: its edge belongs to
        // the cursor.
        let calm = self.spring("calm", if self.grabbing() { 0.0 } else { 1.0 }, anim::SHELL).clamp(0.0, 1.0);
        let growth = if see_through { 0.0 } else { surface * BEAT_GROWTH / self.zoom * self.pulse * calm / shell.width().max(shell.height()) };
        let grow = |from: egui::layers::ShapeIdx| {
            if growth > 0.0 {
                let scale = egui::emath::TSTransform::from_scaling(1.0 + growth);
                let middle = shell.center().to_vec2();
                let transform = egui::emath::TSTransform::from_translation(middle) * scale * egui::emath::TSTransform::from_translation(-middle);
                painter.ctx().graphics_mut(|graphics| {
                    let list = graphics.entry(painter.layer_id());
                    list.transform_after_rounding_range(from, list.next_idx(), transform);
                });
            }
        };
        let drawn = || painter.ctx().graphics_mut(|graphics| graphics.entry(painter.layer_id()).next_idx());
        let from = drawn();
        self.draw_shadow(painter, shell, appear * surface * if see_through { self.backdrop_alpha.value(now) } else { 1.0 });
        if growth > 0.0 && surface > 0.5 {
            self.draw_beat_glow(painter, shell, appear);
        }
        grow(from);
        let floating_hit = self.draw_floating(ui, painter, shown.as_ref(), lyric_scale, appear);
        hits.extend(floating_hit);
        let from = drawn();
        let _ink = paint::ink(self.surface_ink());
        self.draw_shell(ui, painter, shell, appear, see_through);
        self.draw_grab_bar(ui, painter, shell, appear, see_through);
        grow(from);
        hits.extend(self.shell_hits());
        hits
    }

    /// The shell's shadow: 0 14px 34px -14px rgba(0,0,0,.7), 0 2px 8px -2px rgba(0,0,0,.35). Gone
    /// with the card in the see-through lyrics view.
    fn draw_shadow(&self, painter: &egui::Painter, shell: Rect, alpha: f32) {
        let alpha = alpha * self.idle_alpha.value(self.now) * self.skin.look.shadow;
        if alpha > 0.01 {
            let (radius, s) = (self.shell_radius(), self.surface_scale());
            let wide = Shadow { offset: [0, (12.0 * s).round() as i8], blur: (26.0 * s).round() as u8, spread: 0, color: paint::black(0.36 * alpha) };
            let near = Shadow { offset: [0, 2], blur: 6, spread: 0, color: paint::black(0.22 * alpha) };
            painter.add(wide.as_shape(shell.shrink2(vec2(8.0, 6.0) * s), radius));
            painter.add(near.as_shape(shell.shrink(1.0), radius));
        }
    }

    /// A soft light around the overlay on a beat.
    fn draw_beat_glow(&self, painter: &egui::Painter, shell: Rect, alpha: f32) {
        let alpha = alpha * self.idle_alpha.value(self.now) * self.pulse;
        let s = self.surface_scale();
        let glow = Shadow { offset: [0, 0], blur: (22.0 * s).round() as u8, spread: 0, color: paint::with_alpha(self.palette.accent(0.5), self.skin.look.glow * alpha) };
        let out = 5.0 * self.pulse * s;
        painter.add(glow.as_shape(shell.expand(out), self.shell_radius() + out));
    }

    /// The other visualizer on the pill, or large over the artwork.
    fn draw_visualizer(&self, p: &egui::Painter, rect: Rect, small: bool, alpha: f32) {
        // A little lighter than the surface's own colours, to stand out from it.
        let color = |t: f32| self.palette.accent(t).lerp_to_gamma(white(1.0), if small { 0.35 } else { 0.25 });
        self.visualizer.paint(p, self.settings.visualizer_style, &visualizer::Place { rect, small, color: &color, alpha });
    }

    fn floating_rect(&self, scale: f32) -> Rect {
        let h = self.floating_h.value.max(line::scaled(Variant::Floating, scale).height);
        let middle = self.middle();
        let left = middle.x - PILL_W / 2.0 + self.aside(PILL_W);
        let half = self.folded_size().y / 2.0;
        if self.down {
            Rect::from_min_size(pos2(left, middle.y + half + FLOATING_GAP + self.floating_y.value), vec2(PILL_W, h))
        } else {
            Rect::from_min_size(pos2(left, middle.y - half - FLOATING_GAP - h - self.floating_y.value), vec2(PILL_W, h))
        }
    }

    /// The lyrics floating by the pill: only synced words, only while the card is folded away.
    fn draw_floating(&mut self, ui: &Ui, painter: &egui::Painter, shown: Option<&LyricShown>, scale: f32, appear: f32) -> Option<Rect> {
        let now = self.now;
        let empty = self.track.as_ref().is_none_or(|t| t.title.is_empty() && t.artist.is_empty());
        // Not while the points are still those of a card of another size.
        let visible = self.settings.lyrics && !self.expanded && self.zoom_settled() && !empty && shown.is_some_and(|s| s.synced);
        let opacity = if self.idle { self.settings.idle_opacity.clamp(0.2, 1.0) } else { 1.0 };
        let (target, duration) = if visible { (opacity, if self.idle { 0.9 } else { 0.25 }) } else { (0.0, 0.12) };
        self.floating_alpha.set(target, now, duration, 0.0, anim::ease_out);
        let alpha = self.floating_alpha.value(now);
        if visible {
            if alpha < 0.01 {
                // Shown afresh: the line just appears (the box rises in instead).
                self.floating = LineAnim::default();
                self.floating_y.snap(-6.0);
            }
            self.floating.update(shown.map(|s| &s.line), now);
        }
        if alpha <= 0.001 && !visible {
            return None;
        }
        let size = line::scaled(Variant::Floating, scale);
        let rows = line::rows(painter, &mut self.fits, &self.floating, size, PILL_W);
        let dt = self.dt;
        let mut moving = self.floating_h.step(rows as f32 * size.height, dt);
        moving |= self.floating_y.step(if visible { 0.0 } else { -6.0 }, dt);
        let rect = self.floating_rect(scale);
        let response = ui.interact(rect, Id::unique("floating-line"), Sense::click());
        let hovered = visible && response.hovered() && self.floating_hovered;
        moving |= self.floating_scale.step(if hovered { line::HOVER_SCALE } else { 1.0 }, dt);
        if visible && response.clicked() {
            self.open_lyrics(true);
        }
        self.moving |= moving || self.floating.moving(now);
        self.tween_moving(&[self.floating_alpha]);
        let look = line::Look {
            variant: Variant::Floating,
            rect,
            size,
            hovered,
            hover_scale: self.floating_scale.value,
            tint: self.palette.tint,
            alpha: alpha * appear,
        };
        line::paint_line(painter, &mut self.fits, &self.floating, &look, now);
        if visible {
            self.wake_for_next_line();
        }
        visible.then_some(rect)
    }

    /// The shell: backdrop, then the pill and the card crossfading inside it.
    fn draw_shell(&mut self, ui: &Ui, painter: &egui::Painter, shell: Rect, appear: f32, see_through: bool) {
        let now = self.now;
        let mut p = painter.clone();
        p.set_opacity(self.idle_alpha.value(now) * appear);
        let backdrop = self.backdrop_alpha.value(now);
        let radius = self.shell_radius();

        let surface = 1.0 - self.bare.value(now);
        if backdrop * surface > 0.001 {
            self.draw_surface(&p, shell, radius, backdrop * surface);
        }
        let spot = self.spot_alpha.value(now) * if see_through { backdrop } else { surface };
        if spot > 0.001 {
            spotlight::paint(&p, shell, radius, self.spot, self.surface_scale(), &self.gradients.spot, |t| self.palette.accent(t), spot);
        }

        let clip = p.with_clip_rect(shell.intersect(p.clip_rect()));
        let pill_alpha = self.pill_alpha.value(now);
        if pill_alpha > 0.001 {
            let mut pp = clip.clone();
            pp.multiply_opacity(pill_alpha);
            if self.settings.folded == Folded::Logo {
                // Not clipped to the shell: a logo may reach a little past its box.
                let mut lp = p.clone();
                lp.multiply_opacity(pill_alpha);
                let size = self.folded_size();
                let top = if self.down { shell.top() } else { shell.bottom() - size.y };
                self.draw_logo(&lp, Rect::from_min_size(pos2(shell.center().x - size.x / 2.0, top), size));
            } else {
                let top = if self.down { shell.top() } else { shell.bottom() - PILL_H };
                self.draw_pill(&pp, Rect::from_min_size(pos2(shell.left(), top), vec2(shell.width(), PILL_H)));
            }
        }
        let card_alpha = self.card_alpha.value(now);
        if card_alpha > 0.001 {
            let t = self.view_t.value(now);
            let e = self.eq_t.value(now);
            let interactive = self.expanded && card_alpha > 0.5;
            let left = shell.center().x - CARD_W / 2.0;
            let big = self.big_t.value(now);
            // The player slides out to the left for the other views; the equalizer comes in from the right.
            let away = t.max(e).max(big);
            if away < 0.999 {
                let mut cp = clip.clone();
                cp.multiply_opacity(card_alpha * (1.0 - away));
                let height = self.player_height(painter, self.lyric_shown().as_ref());
                let top = if self.down { shell.top() } else { shell.bottom() - height };
                self.draw_player(ui, &cp, pos2(left - 28.0 * away, top), interactive && self.view == View::Player);
            }
            if e > 0.001 {
                let mut ep = clip.clone();
                ep.multiply_opacity(card_alpha * e * (1.0 - big));
                let height = self.eq_height(painter);
                let top = if self.down { shell.top() } else { shell.bottom() - height };
                self.draw_eq_view(ui, &ep, pos2(left + 28.0 * (1.0 - e), top), interactive && self.view == View::Eq);
            }
            if t > 0.001 {
                let mut lp = clip.clone();
                lp.multiply_opacity(card_alpha * t * (1.0 - big));
                let rise = if self.down { -14.0 } else { 14.0 } * (1.0 - t);
                let top = if self.down { shell.top() } else { shell.bottom() - lyrics_view::HEIGHT };
                self.draw_lyrics_view(ui, &lp, pos2(left, top + rise), interactive && self.view == View::Lyrics, see_through);
            }
            if big > 0.001 {
                let mut bp = clip.clone();
                bp.multiply_opacity(card_alpha * big);
                // Laid out at its full size at once: the shell opens over it. The grab bar has the
                // free edge to itself.
                let size = self.big_size() - vec2(0.0, place::GRAB_ROOM);
                let top = if self.down { shell.top() } else { shell.bottom() - size.y };
                let rect = Rect::from_min_size(pos2(shell.center().x - size.x / 2.0, top), size);
                self.draw_big_view(ui, &bp, rect, interactive && self.view == View::Big);
            }
        }
    }

    /// The compact, always-visible state: artwork, title, artist and a few bars.
    fn draw_pill(&mut self, p: &egui::Painter, rect: Rect) {
        let track = self.track.clone();
        let empty = track.as_ref().is_none_or(|t| t.title.is_empty() && t.artist.is_empty());
        let (title, subtitle) = match &track {
            Some(t) if !empty => (
                if t.title.is_empty() { t.app_name.clone() } else { t.title.clone() },
                if t.artist.is_empty() { t.app_name.clone() } else { t.artist.clone() },
            ),
            _ => ("Nothing playing".to_owned(), if self.snapshot.error.is_some() { "Can't read Windows media right now".to_owned() } else { "Start music in any app".to_owned() }),
        };
        let cover = Rect::from_min_size(pos2(rect.left() + 8.0, rect.top() + 8.0), vec2(40.0, 40.0));
        self.draw_cover(p, cover, self.skin.look.cover, 18.0);

        let text_left = cover.right() + 12.0;
        let bars = Rect::from_min_size(pos2(rect.right() - 18.0 - 29.0, rect.center().y - 11.0), vec2(29.0, 22.0));
        // The other visualizer rests there while the music is paused.
        let visual = Rect::from_center_size(pos2(rect.right() - 34.0, rect.center().y), vec2(48.0, 46.0));
        let new = self.settings.new_visualizer;
        let text_right = if new { visual.left() - 10.0 } else { bars.left() - 12.0 };
        let text_w = (text_right - text_left).max(10.0);
        let title_style = paint::Style::new(14.0, fonts::Weight::Bold, 18.0).tracking(-0.005);
        let sub_style = paint::Style::new(12.5, fonts::Weight::Semibold, 17.0);
        let tg = paint::truncated(p, &title, title_style, text_w, egui::Align::LEFT);
        let sg = paint::truncated(p, &subtitle, sub_style, text_w, egui::Align::LEFT);
        let top = rect.center().y - 35.0 / 2.0;
        paint::text(p, &tg, pos2(text_left, top), if empty { white(0.8) } else { white(1.0) }, paint::Fx::default());
        paint::text(p, &sg, pos2(text_left, top + 18.0), white(0.55), paint::Fx::default());
        if !new {
            // The music's levels, in the artwork's tint.
            let look = bars::Look { count: bars::PILL, floor: 0.16, gap: 3.0, bar_width: Some(3.4), round: true, radius_top: 0.0, radius_bottom: 0.0, color: self.palette.tint };
            self.pill_bars.paint(p, bars, &look, 1.0);
        } else if self.settings.visualizer && !empty {
            self.draw_visualizer(p, visual, true, 0.5 + 0.5 * self.visualizer.shown());
        }
    }

    /// The artwork, crossfading between songs, or the placeholder.
    fn draw_cover(&self, p: &egui::Painter, rect: Rect, radius: f32, icon_size: f32) {
        let t = anim::ease_out(((self.now - self.art_changed) as f32 / COVER_FADE).clamp(0.0, 1.0));
        p.rect_filled(rect, radius, white(0.10));
        let draw = |art: &Art, alpha: f32, zoom: f32| {
            let uv = paint::cover_uv(art.aspect, rect);
            // scale(1.04) inside the rounded box: a slightly smaller part of the image.
            let uv = Rect::from_center_size(uv.center(), uv.size() / zoom);
            paint::image(p, rect, radius, art.cover.id(), uv, white(alpha));
        };
        match (&self.old_art, &self.art) {
            (old, Some(art)) => {
                if let Some(old) = old {
                    draw(old, 1.0 - t, 1.0);
                }
                draw(art, if old.is_some() || t < 1.0 { t } else { 1.0 }, 1.0 + 0.04 * (1.0 - t));
            }
            (Some(old), None) => {
                draw(old, 1.0 - t, 1.0);
                self.draw_placeholder(p, rect, radius, icon_size, t);
            }
            (None, None) => self.draw_placeholder(p, rect, radius, icon_size, 1.0),
        }
    }

    /// The other visualizer over the open card's artwork, which is darkened a little for it.
    fn draw_cover_visualizer(&self, p: &egui::Painter, cover: Rect, radius: f32) {
        let shown = self.visualizer.shown();
        if shown <= 0.001 {
            return;
        }
        let radial = self.settings.visualizer_style == VisualizerStyle::Radial;
        p.rect_filled(cover, radius, paint::black(if radial { 0.5 } else { 0.32 } * shown));
        let area = if radial {
            let size = cover.height() - 10.0;
            let ring = Rect::from_center_size(cover.center(), egui::Vec2::splat(size));
            // The artwork again, round, in the ring.
            if let Some(art) = &self.art {
                let disc = Rect::from_center_size(ring.center(), egui::Vec2::splat(size * visualizer::HOLE - 4.0));
                let round = disc.width() / 2.0;
                paint::image(p, disc, round, art.cover.id(), paint::cover_uv(art.aspect, disc), white(shown));
                p.circle_stroke(disc.center(), round, egui::Stroke::new(1.0, white(0.22 * shown)));
            }
            ring
        } else {
            // Below the buttons in its corners.
            Rect::from_min_max(cover.min + vec2(22.0, 40.0), cover.max - vec2(22.0, 12.0))
        };
        self.draw_visualizer(p, area, false, shown);
    }

    fn draw_placeholder(&self, p: &egui::Painter, rect: Rect, radius: f32, icon_size: f32, alpha: f32) {
        paint::image(p, rect, radius, self.gradients.placeholder.id(), paint::FULL_UV, white(alpha));
        paint::icon(p, Icon::Music, rect.center(), icon_size, white(0.55 * alpha), 2.2);
    }

    /// A round button's hover and press scale, and whether it was clicked.
    fn button(&mut self, ui: &Ui, id: &str, rect: Rect, enabled: bool, interactive: bool) -> ButtonState {
        self.no_drag.push(rect);
        if !interactive {
            return ButtonState { hovered: false, clicked: false, scale: self.spring(id, 1.0, anim::PRESS) };
        }
        let response = ui.interact(rect, Id::unique(id), if enabled { Sense::click() } else { Sense::hover() });
        let hovered = enabled && response.hovered() && self.hovered;
        let pressed = enabled && response.is_pointer_button_down_on();
        let target = if pressed { 0.9 } else if hovered { 1.08 } else { 1.0 };
        let scale = self.spring(id, target, anim::PRESS);
        let clicked = enabled && response.clicked();
        if clicked {
            crate::sound::play(crate::sound::Sound::Press);
        }
        ButtonState { hovered, clicked, scale }
    }
}

/// What the settings do to the background picture itself.
fn look_of(settings: &Settings) -> crate::background::Look {
    crate::background::Look { blur: settings.background_blur, color: settings.background_color }
}

/// How much of a beat is left after this long: full at once, then fading, the stronger the slower.
fn pulse_after(passed: Duration, strength: f32) -> f32 {
    let fade = BEAT_FADE_S.0 + (BEAT_FADE_S.1 - BEAT_FADE_S.0) * strength.clamp(0.0, 1.0);
    let left = strength * (-passed.as_secs_f32() / fade).exp();
    if left > 0.02 { left } else { 0.0 }
}

/// The mouse wheel's turn this frame, in the direction it moves content (positive: up).
fn wheel(ui: &Ui) -> f32 {
    ui.input(|i| i.events.iter().map(|e| if let egui::Event::MouseWheel { delta, .. } = e { delta.y } else { 0.0 }).sum())
}

struct ButtonState {
    hovered: bool,
    clicked: bool,
    scale: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One frame with these events: whether the menu was asked for, and whether a lyric line
    /// under the cursor counts as hovered.
    fn frame(ctx: &egui::Context, events: Vec<egui::Event>) -> (bool, bool) {
        let line = Rect::from_min_max(pos2(0.0, 0.0), pos2(200.0, 100.0));
        let mut result = (false, false);
        let input = egui::RawInput { screen_rect: Some(line), events, ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| {
            let hovered = ui.interact(line, Id::unique("line"), Sense::click()).hovered();
            result = (ui.ctx().input(menu_asked).is_some(), hovered);
        });
        // Nothing is painted here.
        output.textures_delta.clear();
        result
    }

    fn right(pressed: bool) -> egui::Event {
        let modifiers = egui::Modifiers::default();
        egui::Event::PointerButton { pos: pos2(50.0, 50.0), button: egui::PointerButton::Secondary, pressed, modifiers }
    }

    #[test]
    fn a_beat_fades_out_completely() {
        assert_eq!(pulse_after(Duration::ZERO, 0.9), 0.9);
        assert!(pulse_after(Duration::from_millis(160), 0.9) < 0.5);
        // A small beat is gone sooner than a big one.
        assert!(pulse_after(Duration::from_millis(150), 0.3) / 0.3 < pulse_after(Duration::from_millis(150), 1.0) / 1.0);
        assert_eq!(pulse_after(Duration::from_secs(1), 1.0), 0.0);
    }

    #[test]
    fn hover_still_works_after_the_right_click_menu() {
        let ctx = egui::Context::default();
        let moved = |x: f32| vec![egui::Event::PointerMoved(pos2(x, 50.0))];
        frame(&ctx, moved(50.0));
        assert_eq!(frame(&ctx, moved(51.0)), (false, true), "hovered before");
        // Nothing on the press. What a menu opened here would leave behind: a button held for
        // good, and no hover.
        assert!(!frame(&ctx, vec![right(true)]).0);
        frame(&ctx, moved(80.0));
        assert!(!frame(&ctx, moved(81.0)).1, "a held button stops the hover");
        // The release asks for the menu, once, and hovering works from then on.
        assert!(frame(&ctx, vec![right(false)]).0);
        assert_eq!(frame(&ctx, moved(60.0)), (false, true));
        assert_eq!(frame(&ctx, moved(61.0)), (false, true));
    }
}

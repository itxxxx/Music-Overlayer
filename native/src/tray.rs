//! Tray icon and its menu.
//!
//! On Windows the icon lives on a hidden window, and its messages are dispatched by the message
//! loop of the thread that created it. That's a thread of its own (`TrayThread`): while a Windows
//! menu is open its thread does nothing else, and on the UI thread the overlay would stand still.
//! Clicks arrive through the crates' global event handlers, which push them into a channel and
//! wake the UI with `repaint`, so nothing has to poll on a timer.
use crate::model::{EqTarget, LyricsSize, Player, Settings, TrayAction};
use crate::usage::Meter;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Once};
use std::thread::JoinHandle;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, TranslateMessage, WM_NULL, WM_QUIT,
};

/// The app's own tray icon (resources/tray.png, 32x32 RGBA).
const ICON_PNG: &[u8] = include_bytes!("../assets/tray.png");
const TOOLTIP: &str = "Music Overlayer";

const ID_SHOW_HIDE: &str = "show-hide";
const ID_OPEN_EQ: &str = "open-eq";
const ID_EQ: &str = "eq";
const ID_EQ_MUSIC: &str = "eq-target-music";
const ID_EQ_DEVICE: &str = "eq-target-device";
const ID_VISUALIZER: &str = "visualizer";
const ID_BEAT: &str = "beat-reaction";
const ID_LYRICS: &str = "lyrics";
const ID_SEE_THROUGH: &str = "see-through";
const ID_RESET: &str = "reset-position";
const ID_RESTART: &str = "restart";
const ID_QUIT: &str = "quit";
const ID_SIZE_PREFIX: &str = "lyrics-size-";
const ID_BROWSERS: &str = "browsers";
/// Followed by the player's app id.
const ID_PLAYER_PREFIX: &str = "player-";

/// What the menu shows, to skip work in `update` when nothing changed.
#[derive(Clone, PartialEq)]
struct Shown {
    lyrics: bool,
    size: LyricsSize,
    see_through: bool,
    visualizer: bool,
    beat_reaction: bool,
    eq: bool,
    eq_target: EqTarget,
    browsers: bool,
    /// Each player, and whether it's shown.
    players: Vec<(Player, bool)>,
}

impl Shown {
    fn of(settings: &Settings, seen: &[Player]) -> Self {
        Self {
            lyrics: settings.lyrics,
            size: settings.lyrics_size,
            see_through: settings.lyrics_see_through,
            visualizer: settings.visualizer,
            beat_reaction: settings.beat_reaction,
            eq: settings.eq.enabled,
            eq_target: settings.eq.target,
            browsers: settings.players.browsers,
            players: seen.iter().map(|player| (player.clone(), settings.players.allows(&player.id, player.kind))).collect(),
        }
    }
}

pub struct Tray {
    /// Held so the icon stays: dropping it removes the icon. None if the shell refused it
    /// (no taskbar running, say). Only the tests read it.
    #[cfg_attr(not(test), allow(dead_code))]
    icon: Option<TrayIcon>,
    /// The icon holds its own handle to the menu; this one lets the tests find its items.
    #[cfg_attr(not(test), allow(dead_code))]
    menu: Menu,
    /// "Using 0.4% CPU and 100 MB of memory".
    usage: MenuItem,
    lyrics: CheckMenuItem,
    sizes: Vec<(LyricsSize, CheckMenuItem)>,
    see_through: CheckMenuItem,
    visualizer: CheckMenuItem,
    beat_reaction: CheckMenuItem,
    eq: CheckMenuItem,
    eq_targets: [(EqTarget, CheckMenuItem); 2],
    /// The players (or a line saying there are none yet), a separator and the browsers' switch.
    players_menu: Submenu,
    browsers: CheckMenuItem,
    players: RefCell<Vec<(Player, CheckMenuItem)>>,
    actions: Receiver<TrayAction>,
    /// None means the menu may not match the settings any more and must be redrawn.
    shown: RefCell<Option<Shown>>,
}

impl Tray {
    /// Must be created on the thread whose message loop serves it: the icon's window and the
    /// menu belong to it.
    pub fn new(settings: &Settings, repaint: impl Fn() + Send + Sync + 'static) -> Tray {
        let usage = MenuItem::new(TOOLTIP, false, None);
        let show_hide = MenuItem::with_id(ID_SHOW_HIDE, "Show/hide overlay", true, None);
        // The equalizer: menu.ts's "Equalizer…", then its switch and target (as the view words them).
        let open_eq = MenuItem::with_id(ID_OPEN_EQ, "Equalizer…", true, None);
        let eq = CheckMenuItem::with_id(ID_EQ, "Equalizer on", true, settings.eq.enabled, None);
        let eq_targets = [
            (EqTarget::Music, CheckMenuItem::with_id(ID_EQ_MUSIC, "Music only", true, settings.eq.target == EqTarget::Music, None)),
            (EqTarget::Device, CheckMenuItem::with_id(ID_EQ_DEVICE, "Everything", true, settings.eq.target == EqTarget::Device, None)),
        ];
        let target_menu = Submenu::new("Equalizer applies to", true);
        for (_, item) in &eq_targets {
            let _ = target_menu.append(item);
        }
        let visualizer = CheckMenuItem::with_id(ID_VISUALIZER, "Visualizer", true, settings.visualizer, None);
        let beat_reaction = CheckMenuItem::with_id(ID_BEAT, "Beat reaction", true, settings.beat_reaction, None);
        let lyrics = CheckMenuItem::with_id(ID_LYRICS, "Lyrics", true, settings.lyrics, None);
        let sizes: Vec<(LyricsSize, CheckMenuItem)> = LyricsSize::ALL
            .iter()
            .enumerate()
            .map(|(index, &size)| {
                let item = CheckMenuItem::with_id(
                    format!("{ID_SIZE_PREFIX}{index}"),
                    size.label(),
                    true,
                    size == settings.lyrics_size,
                    None,
                );
                (size, item)
            })
            .collect();
        let size_menu = Submenu::new("Lyrics size", true);
        for (_, item) in &sizes {
            let _ = size_menu.append(item);
        }
        let see_through =
            CheckMenuItem::with_id(ID_SEE_THROUGH, "See-through lyrics view", true, settings.lyrics_see_through, None);
        let players_menu = Submenu::new("Players", true);
        let browsers = CheckMenuItem::with_id(
            ID_BROWSERS,
            "Show browser tabs (SoundCloud, YouTube Music…)",
            true,
            settings.players.browsers,
            None,
        );
        let _ = players_menu.append_items(&[&no_players(), &PredefinedMenuItem::separator(), &browsers]);
        let reset = MenuItem::with_id(ID_RESET, "Reset position", true, None);
        let restart = MenuItem::with_id(ID_RESTART, "Restart", true, None);
        let quit = MenuItem::with_id(ID_QUIT, "Quit", true, None);

        let menu = Menu::new();
        let _ = menu.append_items(&[
            &usage,
            &PredefinedMenuItem::separator(),
            &show_hide,
            &open_eq,
            &eq,
            &target_menu,
            &PredefinedMenuItem::separator(),
            &visualizer,
            &beat_reaction,
            &lyrics,
            &size_menu,
            &see_through,
            &PredefinedMenuItem::separator(),
            &players_menu,
            &reset,
            &restart,
            &quit,
        ]);

        let (sender, actions) = mpsc::channel();
        install_handlers(sender, Arc::new(repaint));

        let mut builder = TrayIconBuilder::new()
            .with_tooltip(TOOLTIP)
            .with_menu(Box::new(menu.clone()))
            // Left click shows or hides the overlay; the menu is on the right button only.
            // Like Electron's tray, a double click counts as two clicks (shown, then hidden).
            .with_menu_on_left_click(false);
        match load_icon() {
            Ok(icon) => builder = builder.with_icon(icon),
            Err(err) => eprintln!("Tray icon image: {err}"),
        }
        let icon = builder.build().inspect_err(|err| eprintln!("Tray icon: {err}")).ok();

        Tray {
            icon,
            menu,
            usage,
            lyrics,
            sizes,
            see_through,
            visualizer,
            beat_reaction,
            eq,
            eq_targets,
            players_menu,
            browsers,
            players: RefCell::default(),
            actions,
            shown: RefCell::new(Some(Shown::of(settings, &[]))),
        }
    }

    /// What was clicked since the last call.
    pub fn poll(&self) -> Vec<TrayAction> {
        let actions: Vec<TrayAction> = self.actions.try_iter().collect();
        if actions.iter().any(|action| !matches!(action, TrayAction::ShowHide | TrayAction::OpenEq)) {
            // Windows flips a check item's mark by itself when it's clicked, and a click on a size
            // doesn't clear the old one, so redraw the marks from the settings on the next update.
            *self.shown.borrow_mut() = None;
        }
        actions
    }

    /// Shows the settings' state in the menu (checkmarks).
    #[cfg(test)]
    pub fn update(&self, settings: &Settings, seen: &[Player]) {
        self.show(Shown::of(settings, seen));
    }

    fn show(&self, wanted: Shown) {
        if self.shown.borrow().as_ref() == Some(&wanted) {
            return;
        }
        self.lyrics.set_checked(wanted.lyrics);
        self.see_through.set_checked(wanted.see_through);
        self.visualizer.set_checked(wanted.visualizer);
        self.beat_reaction.set_checked(wanted.beat_reaction);
        self.eq.set_checked(wanted.eq);
        for (target, item) in &self.eq_targets {
            item.set_checked(*target == wanted.eq_target);
        }
        for (size, item) in &self.sizes {
            item.set_checked(*size == wanted.size);
        }
        self.browsers.set_checked(wanted.browsers);
        self.show_players(&wanted.players);
        *self.shown.borrow_mut() = Some(wanted);
    }

    /// The marks of the players, and their items when there are other ones than before.
    fn show_players(&self, wanted: &[(Player, bool)]) {
        let mut items = self.players.borrow_mut();
        if !items.iter().map(|(player, _)| player).eq(wanted.iter().map(|(player, _)| player)) {
            for _ in 0..items.len().max(1) {
                self.players_menu.remove_at(0);
            }
            *items = wanted.iter().map(|(player, on)| (player.clone(), player_item(player, *on))).collect();
            for (position, (_, item)) in items.iter().enumerate() {
                let _ = self.players_menu.insert(item, position);
            }
            if items.is_empty() {
                let _ = self.players_menu.insert(&no_players(), 0);
            }
        }
        for ((_, item), (_, on)) in items.iter().zip(wanted) {
            item.set_checked(*on);
        }
    }
}

fn no_players() -> MenuItem {
    MenuItem::new("Players show up here once they play something", false, None)
}

fn player_item(player: &Player, on: bool) -> CheckMenuItem {
    let note = player.note().map(|note| format!(" ({note})")).unwrap_or_default();
    // A single & would underline the letter after it.
    let label = format!("{}{note}", player.name).replace('&', "&&");
    CheckMenuItem::with_id(format!("{ID_PLAYER_PREFIX}{}", player.id), label, true, on, None)
}

/// The tray on its own thread, as the UI holds it.
pub struct TrayThread {
    actions: Receiver<TrayAction>,
    /// What the menu should show, when that has changed.
    wanted: Arc<Mutex<Option<Shown>>>,
    /// The thread's id, for waking its message loop.
    id: u32,
    thread: Option<JoinHandle<()>>,
}

impl TrayThread {
    /// None if the thread couldn't start (then there's just no icon).
    pub fn start(settings: &Settings, repaint: impl Fn() + Send + Sync + 'static) -> Option<TrayThread> {
        let wanted: Arc<Mutex<Option<Shown>>> = Arc::default();
        let (sender, actions) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        let (for_thread, settings) = (wanted.clone(), settings.clone());
        let thread = std::thread::Builder::new()
            .name("tray".into())
            .spawn(move || {
                // Clicks are handled in this thread's loop, right after the message they came with.
                let tray = Tray::new(&settings, || {});
                // SAFETY: a plain query. The icon's window has given this thread its message queue.
                let _ = ready.send(unsafe { GetCurrentThreadId() });
                serve(&tray, &for_thread, |action| {
                    if sender.send(action).is_ok() {
                        repaint();
                    }
                });
            })
            .ok()?;
        let id = started.recv().ok()?;
        Some(TrayThread { actions, wanted, id, thread: Some(thread) })
    }

    /// What was picked since the last call.
    pub fn poll(&self) -> Vec<TrayAction> {
        self.actions.try_iter().collect()
    }

    /// Shows the settings' state and the players in the menu.
    pub fn update(&self, settings: &Settings, seen: &[Player]) {
        *self.wanted.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Shown::of(settings, seen));
        self.post(WM_NULL);
    }

    fn post(&self, message: u32) {
        // SAFETY: posting to a thread by id; one that's gone just fails.
        unsafe {
            let _ = PostThreadMessageW(self.id, message, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for TrayThread {
    /// Waits for the thread, so the icon is gone with the app.
    fn drop(&mut self) {
        self.post(WM_QUIT);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The tray thread's message loop, until WM_QUIT.
fn serve(tray: &Tray, wanted: &Mutex<Option<Shown>>, picked: impl Fn(TrayAction)) {
    let mut meter = Meter::default();
    let mut message = MSG::default();
    // SAFETY: a standard message loop; GetMessageW answers 0 for WM_QUIT and -1 for an error.
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&message);
            // An open menu stays in here until it closes.
            DispatchMessageW(&message);
        }
        for action in tray.poll() {
            picked(action);
        }
        if let Some(shown) = wanted.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
            tray.show(shown);
        }
        // The cursor is on the icon: the menu may open next.
        if POINTED.swap(false, Ordering::Relaxed) {
            meter.tick();
            if let Some(usage) = meter.latest() {
                tray.usage.set_text(usage.line());
            }
        }
    }
}

fn load_icon() -> Result<Icon, String> {
    let image = image::load_from_memory_with_format(ICON_PNG, image::ImageFormat::Png)
        .map_err(|err| err.to_string())?
        .into_rgba8();
    let (width, height) = image.dimensions();
    Icon::from_rgba(image.into_raw(), width, height).map_err(|err| err.to_string())
}

/// Where clicks go: the newest Tray's channel and repaint callback.
struct Sink {
    sender: Sender<TrayAction>,
    repaint: Arc<dyn Fn() + Send + Sync>,
}

static SINK: Mutex<Option<Sink>> = Mutex::new(None);
static HANDLERS: Once = Once::new();
/// The cursor has been over the icon since the tray's loop last looked.
static POINTED: AtomicBool = AtomicBool::new(false);

/// The crates' handlers are process-wide, and tray-icon only keeps the first one it's given, so
/// they're installed once and read the current Tray's channel from SINK.
fn install_handlers(sender: Sender<TrayAction>, repaint: Arc<dyn Fn() + Send + Sync>) {
    *SINK.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Sink { sender, repaint });
    HANDLERS.call_once(|| {
        MenuEvent::set_event_handler(Some(Arc::new(|event: MenuEvent| {
            if let Some(action) = action_for(&event.id) {
                deliver(action);
            }
        })));
        TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
            POINTED.store(true, Ordering::Relaxed);
            // Only a finished left click counts. Hovering sends a stream of move events, which
            // must not wake the UI.
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                deliver(TrayAction::ShowHide);
            }
        }));
    });
}

fn deliver(action: TrayAction) {
    let (sender, repaint) = {
        let sink = SINK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(sink) = sink.as_ref() else { return };
        (sink.sender.clone(), sink.repaint.clone())
    };
    // Called outside the lock, in case repaint ever leads back here.
    if sender.send(action).is_ok() {
        repaint();
    }
}

fn action_for(id: &MenuId) -> Option<TrayAction> {
    let id = id.as_ref();
    match id {
        ID_SHOW_HIDE => Some(TrayAction::ShowHide),
        ID_OPEN_EQ => Some(TrayAction::OpenEq),
        ID_EQ => Some(TrayAction::ToggleEq),
        ID_EQ_MUSIC => Some(TrayAction::SetEqTarget(EqTarget::Music)),
        ID_EQ_DEVICE => Some(TrayAction::SetEqTarget(EqTarget::Device)),
        ID_VISUALIZER => Some(TrayAction::ToggleVisualizer),
        ID_BEAT => Some(TrayAction::ToggleBeatReaction),
        ID_LYRICS => Some(TrayAction::ToggleLyrics),
        ID_SEE_THROUGH => Some(TrayAction::ToggleSeeThrough),
        ID_BROWSERS => Some(TrayAction::ToggleBrowsers),
        ID_RESET => Some(TrayAction::ResetPosition),
        ID_RESTART => Some(TrayAction::Restart),
        ID_QUIT => Some(TrayAction::Quit),
        _ => {
            if let Some(player) = id.strip_prefix(ID_PLAYER_PREFIX) {
                return Some(TrayAction::TogglePlayer(player.to_owned()));
            }
            let index: usize = id.strip_prefix(ID_SIZE_PREFIX)?.parse().ok()?;
            LyricsSize::ALL.get(index).map(|&size| TrayAction::SetLyricsSize(size))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PlayerKind;

    #[test]
    fn icon_decodes() {
        let image = image::load_from_memory(ICON_PNG).unwrap().into_rgba8();
        assert_eq!(image.dimensions(), (32, 32));
        assert!(image.pixels().any(|pixel| pixel[3] > 0), "icon is fully transparent");
        load_icon().unwrap();
    }

    #[test]
    fn menu_ids_map_to_actions() {
        assert_eq!(action_for(&MenuId::new(ID_SHOW_HIDE)), Some(TrayAction::ShowHide));
        assert_eq!(action_for(&MenuId::new(ID_QUIT)), Some(TrayAction::Quit));
        assert_eq!(action_for(&MenuId::new(ID_RESET)), Some(TrayAction::ResetPosition));
        assert_eq!(action_for(&MenuId::new(ID_RESTART)), Some(TrayAction::Restart));
        assert_eq!(action_for(&MenuId::new(ID_OPEN_EQ)), Some(TrayAction::OpenEq));
        assert_eq!(action_for(&MenuId::new(ID_EQ)), Some(TrayAction::ToggleEq));
        assert_eq!(action_for(&MenuId::new(ID_EQ_MUSIC)), Some(TrayAction::SetEqTarget(EqTarget::Music)));
        assert_eq!(action_for(&MenuId::new(ID_EQ_DEVICE)), Some(TrayAction::SetEqTarget(EqTarget::Device)));
        assert_eq!(action_for(&MenuId::new(ID_VISUALIZER)), Some(TrayAction::ToggleVisualizer));
        assert_eq!(action_for(&MenuId::new(ID_BEAT)), Some(TrayAction::ToggleBeatReaction));
        for (index, size) in LyricsSize::ALL.iter().enumerate() {
            let id = MenuId::new(format!("{ID_SIZE_PREFIX}{index}"));
            assert_eq!(action_for(&id), Some(TrayAction::SetLyricsSize(*size)));
        }
        assert_eq!(action_for(&MenuId::new(format!("{ID_SIZE_PREFIX}6"))), None);
        assert_eq!(action_for(&MenuId::new(ID_BROWSERS)), Some(TrayAction::ToggleBrowsers));
        let player = player_item(&Player { id: "Spotify.exe".into(), name: "Spotify".into(), kind: PlayerKind::Music }, true);
        assert_eq!(action_for(player.id()), Some(TrayAction::TogglePlayer("Spotify.exe".into())));
        assert_eq!(action_for(&MenuId::new("something-else")), None);
    }

    /// Puts a real icon in the notification area, sends its window the messages that clicks on
    /// menu items and on the icon produce, and runs a message loop on this thread the way winit
    /// does. Checks the path from those window messages to `poll` and `repaint`, that `update`
    /// fixes the marks Windows changes by itself, and that a second Tray still gets events.
    /// Not checked: that the shell turns a real mouse click into these messages, and how the menu
    /// looks. Ignored by default because it briefly shows icons in the taskbar.
    #[test]
    #[ignore]
    #[cfg(windows)]
    fn tray_round_trip() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tray_icon::menu::ContextMenu;
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMenuItemCount, GetMenuItemID, GetSubMenu, HMENU, MSG, PM_REMOVE, PeekMessageW, PostMessageW,
            TranslateMessage, WM_COMMAND, WM_LBUTTONUP,
        };

        // tray-icon's private callback message for icon clicks.
        const WM_USER_TRAYICON: u32 = 6002;

        fn pump() {
            let mut msg = MSG::default();
            for _ in 0..20 {
                unsafe {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        fn hwnd_of(tray: &Tray) -> HWND {
            HWND(tray.icon.as_ref().expect("tray icon wasn't created").window_handle() as _)
        }
        /// Posts the WM_COMMAND a click on the item at `position` of `menu` sends.
        fn command(hwnd: HWND, menu: HMENU, position: i32) {
            unsafe {
                let id = GetMenuItemID(menu, position);
                assert_ne!(id, u32::MAX, "no command at position {position}");
                PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(id as usize), LPARAM(0)).unwrap();
            }
        }

        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = wakes.clone();
        let settings = Settings::default();
        let tray = Tray::new(&settings, move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        pump();
        let hwnd = hwnd_of(&tray);
        let hmenu = HMENU(tray.menu.hpopupmenu() as _);
        // 0 usage, 1 separator, 2 Show/hide, 3 Equalizer…, 4 Equalizer on, 5 Equalizer applies to,
        // 6 separator, 7 Visualizer, 8 Beat reaction, 9 Lyrics, 10 Lyrics size, 11 See-through,
        // 12 separator, 13 Players, 14 Reset position, 15 Restart, 16 Quit.
        let targets = unsafe { GetSubMenu(hmenu, 5) };
        assert!(!targets.is_invalid(), "no Equalizer applies to submenu");
        let sizes = unsafe { GetSubMenu(hmenu, 10) };
        assert!(!sizes.is_invalid(), "no Lyrics size submenu");

        command(hwnd, hmenu, 2); // Show/hide overlay
        command(hwnd, hmenu, 3); // Equalizer…
        command(hwnd, hmenu, 4); // Equalizer on
        command(hwnd, targets, 1); // Everything
        command(hwnd, hmenu, 7); // Visualizer
        command(hwnd, hmenu, 8); // Beat reaction
        command(hwnd, hmenu, 9); // Lyrics
        command(hwnd, sizes, 2); // Large
        command(hwnd, hmenu, 11); // See-through lyrics view
        command(hwnd, hmenu, 16); // Quit
        pump();
        assert_eq!(
            tray.poll(),
            vec![
                TrayAction::ShowHide,
                TrayAction::OpenEq,
                TrayAction::ToggleEq,
                TrayAction::SetEqTarget(EqTarget::Device),
                TrayAction::ToggleVisualizer,
                TrayAction::ToggleBeatReaction,
                TrayAction::ToggleLyrics,
                TrayAction::SetLyricsSize(LyricsSize::Large),
                TrayAction::ToggleSeeThrough,
                TrayAction::Quit,
            ]
        );
        assert_eq!(wakes.load(Ordering::SeqCst), 10, "repaint wasn't called once per click");
        assert!(tray.poll().is_empty());

        // A left click on the icon. tray-icon drops it unless the shell can say where the icon
        // is, which it can't while the icon sits in the closed "hidden icons" flyout.
        if tray.icon.as_ref().unwrap().rect().is_some() {
            unsafe { PostMessageW(Some(hwnd), WM_USER_TRAYICON, WPARAM(0), LPARAM(WM_LBUTTONUP as isize)).unwrap() };
            pump();
            assert_eq!(tray.poll(), vec![TrayAction::ShowHide]);
        } else {
            eprintln!("icon is in the hidden icons flyout: left click not checked");
        }

        // Windows checked Large itself but left Normal checked too; update sorts it out.
        assert!(tray.sizes[1].1.is_checked() && tray.sizes[2].1.is_checked());
        // Windows checked Everything itself but left Music only checked too.
        assert!(tray.eq_targets[0].1.is_checked() && tray.eq_targets[1].1.is_checked());
        let mut applied = Settings { lyrics: false, lyrics_size: LyricsSize::Large, lyrics_see_through: true, visualizer: false, ..settings };
        applied.eq.enabled = false;
        applied.eq.target = EqTarget::Device;
        tray.update(&applied, &[]);
        let checked: Vec<bool> = tray.sizes.iter().map(|(_, item)| item.is_checked()).collect();
        assert_eq!(checked, [false, false, true, false, false, false]);
        assert!(!tray.lyrics.is_checked());
        assert!(tray.see_through.is_checked());
        assert!(!tray.visualizer.is_checked());
        assert!(!tray.eq.is_checked());
        assert!(!tray.eq_targets[0].1.is_checked() && tray.eq_targets[1].1.is_checked());

        // If the app ignores a click, update puts the mark back.
        command(hwnd, sizes, 2); // Large again: Windows unchecks it
        pump();
        assert_eq!(tray.poll(), vec![TrayAction::SetLyricsSize(LyricsSize::Large)]);
        assert!(!tray.sizes[2].1.is_checked());
        tray.update(&applied, &[]);
        assert!(tray.sizes[2].1.is_checked());

        // Players: a line saying there are none, then the ones seen, in front of the browsers' switch.
        let players = unsafe { GetSubMenu(hmenu, 13) };
        assert!(!players.is_invalid(), "no Players submenu");
        let count = || unsafe { GetMenuItemCount(Some(players)) };
        assert_eq!(count(), 3);
        let seen = [("Spotify.exe", "Spotify", PlayerKind::Music), ("Discord.exe", "Discord", PlayerKind::Other)]
            .map(|(id, name, kind)| Player { id: id.into(), name: name.into(), kind });
        tray.update(&applied, &seen);
        assert_eq!(count(), 4);
        let marks = || tray.players.borrow().iter().map(|(_, item)| item.is_checked()).collect::<Vec<_>>();
        assert_eq!(marks(), [true, false]);
        command(hwnd, players, 1); // Discord
        command(hwnd, players, 3); // Browser tabs
        pump();
        assert_eq!(tray.poll(), vec![TrayAction::TogglePlayer("Discord.exe".into()), TrayAction::ToggleBrowsers]);
        applied.players.toggle("Discord.exe", PlayerKind::Other);
        applied.players.toggle("Spotify.exe", PlayerKind::Music);
        tray.update(&applied, &seen);
        assert_eq!(marks(), [false, true]);
        assert!(tray.browsers.is_checked());
        tray.update(&applied, &[]);
        assert_eq!(count(), 3);

        // The crates' handlers are process-wide and set once; a new Tray must still get events.
        drop(tray);
        let second = Tray::new(&applied, || {});
        pump();
        command(hwnd_of(&second), HMENU(second.menu.hpopupmenu() as _), 16); // Quit
        pump();
        assert_eq!(second.poll(), vec![TrayAction::Quit]);
    }

    /// The tray on its own thread: a click reaches the UI's side, and dropping it ends the
    /// thread. Ignored by default because it briefly shows an icon in the taskbar.
    #[test]
    #[ignore]
    fn tray_thread_round_trip() {
        let (woken, wakes) = mpsc::channel();
        let woken = Mutex::new(woken);
        let tray = TrayThread::start(&Settings::default(), move || {
            let _ = woken.lock().unwrap().send(());
        })
        .unwrap();
        // As if picked in the menu; the next message makes the loop look.
        deliver(TrayAction::ToggleLyrics);
        tray.update(&Settings { lyrics: false, ..Settings::default() }, &[]);
        wakes.recv_timeout(std::time::Duration::from_secs(3)).expect("the UI wasn't woken");
        assert_eq!(tray.poll(), vec![TrayAction::ToggleLyrics]);
        let start = std::time::Instant::now();
        drop(tray);
        assert!(start.elapsed().as_secs() < 2, "the thread didn't end");
    }
}

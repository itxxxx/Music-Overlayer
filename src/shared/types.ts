// Types and constants shared by the Electron main process, the preload script and the UI.

export type PlaybackStatus = 'closed' | 'opened' | 'changing' | 'stopped' | 'playing' | 'paused'
export type RepeatMode = 'none' | 'track' | 'list'

/** One media session as reported by Windows (Spotify, a browser tab, Deezer, ...). */
export interface MediaSession {
  /** Windows app id of the player, e.g. "Spotify.exe" or "chrome". */
  appId: string
  /** Friendly player name, e.g. "Spotify". */
  appName: string
  title: string
  artist: string
  album: string
  status: PlaybackStatus
  /** Position at the moment `updatedAt` was sampled. */
  positionMs: number
  /** 0 when the player doesn't publish a timeline. */
  durationMs: number
  /** Unix time (ms) that `positionMs` refers to. */
  updatedAt: number
  rate: number
  canPlayPause: boolean
  canNext: boolean
  canPrev: boolean
  canSeek: boolean
  canShuffle: boolean
  canRepeat: boolean
  shuffle: boolean | null
  repeat: RepeatMode | null
  /** Changes whenever the track changes; covers are matched against it. */
  trackKey: string
  /** How many players currently have a media session. */
  sessionCount: number
  /**
   * The player's level in the Windows volume mixer (0–1), or null when it can't be found.
   * For a browser tab this is the whole browser: Windows has no volume per tab.
   */
  volume: number | null
  muted: boolean | null
  /**
   * The overlay's own boost on top of `volume`, 1–2 (2 is 200%). Above 1 the player's sound goes
   * through VB-CABLE so the overlay can turn it up. Set by the main process, not the player.
   */
  boost?: number
}

export interface MediaCover {
  trackKey: string
  /** data: URL of the artwork, or null when the player has none. */
  dataUrl: string | null
  /** Where the artwork came from: the player itself, or an online lookup by title and artist. */
  source?: 'player' | 'online'
}

export type BridgeState = 'starting' | 'ready' | 'error' | 'unsupported' | 'demo'

export interface BridgeStatus {
  state: BridgeState
  message?: string
}

export type MediaCommand =
  | { type: 'toggle' | 'play' | 'pause' | 'next' | 'prev' | 'cycle-session' }
  | { type: 'seek'; positionMs: number }
  | { type: 'shuffle'; value: boolean }
  | { type: 'repeat'; value: RepeatMode }
  /** The player's volume-mixer level, 0–1. */
  /** `app`: a given player instead of the shown one (only the main process sets it). */
  | { type: 'volume'; value: number; app?: string }
  | { type: 'mute'; value: boolean }

/** A command the player turned down, e.g. shuffle in a player that ignores it. */
export interface MediaRefusal {
  command: MediaCommand['type']
  at: number
}

/** Which way the card opens from the pill. Chosen so the card always fits on screen. */
export type ExpandDirection = 'down' | 'up'

/** Pill centre in screen coordinates (DIP). */
export interface PillPosition {
  cx: number
  cy: number
}

/** Interactive area of the widget, relative to the window. */
export interface HitRect {
  x: number
  y: number
  width: number
  height: number
  /** The page's own width, to catch a page whose pixels aren't the window's. */
  viewWidth?: number
  /**
   * The lyrics floating by the pill: it takes the mouse too (hover, click), but the pointer
   * resting on it mustn't open the card.
   */
  extra?: { x: number; y: number; width: number; height: number } | null
}

export interface WidgetSettings {
  /** Opacity of the pill once it has faded (0–1). */
  idleOpacity: number
  /** How long the pill waits before fading. */
  idleDelayMs: number
  /** How long the pointer must rest on the pill before the card opens. */
  hoverDelayMs: number
  visualizer: boolean
  /** Show generated tracks instead of real media sessions. */
  demo: boolean
  /** Look up artwork by title and artist when a player shares none. */
  onlineCovers: boolean
  /** Show the song's lyrics (from LRCLIB) under the pill and in the card. */
  lyrics: boolean
  /** How big the lyrics' words are, everywhere they show. */
  lyricsSize: LyricsSize
  /** The big lyrics view without the card behind it: only the words, over whatever is on screen. */
  lyricsSeeThrough: boolean
}

export type LyricsSize = 'small' | 'normal' | 'large' | 'xlarge' | 'huge' | 'giant'

/** The lyrics' sizes, smallest first: what the menu calls them and how much bigger the words get. */
export const LYRICS_SIZES: Record<LyricsSize, { label: string; scale: number }> = {
  small: { label: 'Small', scale: 0.85 },
  normal: { label: 'Normal', scale: 1 },
  large: { label: 'Large', scale: 1.2 },
  xlarge: { label: 'Extra large', scale: 1.45 },
  huge: { label: 'Huge', scale: 1.75 },
  giant: { label: 'Giant', scale: 2.1 }
}

export interface EqUserPreset {
  id: string
  name: string
  gains: number[]
}

/**
 * What the equalizer changes. "music": only the player the overlay shows (its sound goes
 * through VB-CABLE and the overlay equalizes it). "device": everything on the output device,
 * through Equalizer APO.
 */
export type EqTarget = 'music' | 'device'

export interface EqSettings {
  enabled: boolean
  target: EqTarget
  /** One gain (dB) per band in EQ_BANDS. */
  gains: number[]
  /** Manual preamp (dB). Automatic headroom is added on top so boosts never clip. */
  preamp: number
  /** Built-in preset id, a user preset id, or "custom". */
  presetId: string
  userPresets: EqUserPreset[]
}

export interface EqStatus {
  /** False on platforms where Equalizer APO can't exist. */
  supported: boolean
  /** The audio engine (Equalizer APO) is installed. */
  installed: boolean
  /** Equalizer APO's config.txt includes the widget's settings file. */
  connected: boolean
  /** The widget is downloading/running the engine's installer. */
  installing: boolean
  /** The engine was just installed; Windows must restart before it's heard. */
  restartPending: boolean
  configDir: string | null
  canOpenEditor: boolean
  error: string | null
}

/** The music-only equalizer: VB-CABLE, routing and the overlay's own audio path. */
export interface MusicEqStatus {
  /** Windows only. */
  supported: boolean
  /** VB-CABLE's playback side ("CABLE Input") is there. */
  cable: boolean
  /** Windows lets the overlay choose another app's output device. */
  routing: boolean
  /** The overlay is downloading or running VB-CABLE's setup. */
  installing: boolean
  /** VB-CABLE was installed but doesn't show up yet: Windows must restart. */
  restartPending: boolean
  /** The player being equalized right now (its name), or null. */
  active: string | null
  /** Volume can go above 100% (VB-CABLE is there and Windows lets the overlay route players). */
  boostAvailable: boolean
  error: string | null
}

/** What the main process asks of the window's audio path (VB-CABLE in, speakers out). */
export interface PipelineRequest {
  run: boolean
  /** Apply the equalizer (music-only mode with the equalizer on); otherwise stay flat. */
  equalize: boolean
  /** Gain on top, 1–2, with a limiter so it can't clip. */
  boost: number
  /**
   * Make-up gain: the player plays into the cable at a whisper (so a screen share doesn't get
   * the music twice), this turns it back up to the level the user chose. Applied first. 1 while
   * the player isn't turned down.
   */
  makeup: number
  /**
   * Clip what comes off the cable at this level before the make-up gain (1: no clipping). Just
   * above the whisper: if the player gets turned up behind the overlay's back, it can't come
   * out many times too loud.
   */
  ceiling: number
}

/** Where the app's own updates stand (see src/main/updater.ts). */
export type UpdateStatus =
  /** Running from source: nothing to update. */
  | { state: 'unsupported' }
  | { state: 'idle' }
  | { state: 'checking'; manual: boolean }
  /** A check asked for from the menu found nothing newer. */
  | { state: 'latest'; version: string }
  | { state: 'downloading'; version: string; percent: number }
  /** Downloaded: "Restart to update" installs it. */
  | { state: 'ready'; version: string }
  /** The portable app: a newer version is out, to download from the releases page. */
  | { state: 'available'; version: string }
  | { state: 'error'; message: string }

export type WidgetCommand = 'open-eq' | 'expand'

/** What the lyrics lookup is asked for: the shown track. */
export interface LyricsQuery {
  title: string
  artist: string
  album: string
  /** 0 when the player doesn't publish a timeline. */
  durationMs: number
}

export interface LyricLine {
  /** When the line starts. 0 for every line of lyrics that aren't synced. */
  timeMs: number
  /** Empty for a pause between verses. */
  text: string
}

/** Lyrics from LRCLIB (lrclib.net) for one track. */
export interface LyricsResult {
  /** "none": nothing found; "error": couldn't ask (offline, say), worth asking again later. */
  status: 'found' | 'instrumental' | 'none' | 'error'
  /** Lines come with times (Spotify-style lyrics); otherwise they're plain text. */
  synced: boolean
  lines: LyricLine[]
  /**
   * Set when no song matched for sure (a SoundCloud upload under the uploader's name, say) and
   * these are the closest match's lyrics: the song and artist they are for.
   */
  guess?: { title: string; artist: string }
  /** Where the lyrics come from, shown under them (Unison asks for the submitter too). */
  credit?: LyricsCredit
  /** The song the lyrics belong to: its length and tempo tell how fast an edit of it plays. */
  song?: LyricsSong
  /** The title says it's a sped up or slowed edit ("sped up", "nightcore"...). */
  speedEdit?: boolean
}

/** The song behind a lyric, each figure if known. */
export interface LyricsSong {
  title: string
  artist: string
  /** The length of the version the lyrics' times are for (seconds). */
  durationS: number | null
  /** The original release's tempo (BPM) and length (seconds), from Deezer. */
  bpm: number | null
  bpmDurationS?: number | null
}

/** A lyrics credit: "Lyrics from <source> · submitted by <by>", each linked when it has a page. */
export interface LyricsCredit {
  source: string
  sourceUrl?: string
  by?: string
  byUrl?: string
}

export interface InitialState {
  platform: string
  settings: WidgetSettings
  eq: EqSettings
  eqStatus: EqStatus
  musicEq: MusicEqStatus
  update: UpdateStatus
  /** Only for tests: the recording device that stands in for VB-CABLE's "CABLE Output". */
  testCableInput?: string
  direction: ExpandDirection
  media: {
    session: MediaSession | null
    cover: MediaCover | null
    status: BridgeStatus
  }
}

/** Window geometry. The pill sits in the vertical middle so the card can open up or down. */
export const GEOMETRY = {
  windowWidth: 360,
  windowHeight: 900,
  pillWidth: 288,
  pillHeight: 56,
  cardWidth: 320,
  cardMaxHeight: 470
} as const

export const APP_NAME = 'Music Overlayer'
/** Who made the app, and where the credit's name links to (their Discord profile). */
export const APP_AUTHOR = 'ITX'
export const APP_AUTHOR_URL = 'https://discord.com/users/666320003607429170'
export const APP_CREDIT = `made by ${APP_AUTHOR}`

/** Distance from the window top to the pill top. */
export const PILL_TOP = (GEOMETRY.windowHeight - GEOMETRY.pillHeight) / 2

export const DEFAULT_WIDGET_SETTINGS: WidgetSettings = {
  idleOpacity: 0.75,
  idleDelayMs: 4000,
  hoverDelayMs: 300,
  visualizer: true,
  demo: false,
  onlineCovers: false,
  lyrics: false,
  lyricsSize: 'normal',
  lyricsSeeThrough: false
}

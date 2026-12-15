import { Menu, type MenuItemConstructorOptions } from 'electron'
import { classifyPlayer, isPlayerAllowed, type PlayerFilter } from '../shared/apps'
import { APP_CREDIT, APP_NAME, LYRICS_SIZES, type EqStatus, type LyricsSize, type UpdateStatus, type WidgetSettings } from '../shared/types'

export interface MenuContext {
  visible: boolean
  settings: WidgetSettings
  eqStatus: EqStatus
  players: PlayerFilter
  /** Players seen since the app started. */
  seenApps: string[]
  isWindows: boolean
  /** e.g. "Using 1.2% CPU and 180 MB of memory": everything the overlay runs, together. */
  usage: string | null
  update: UpdateStatus
  checkForUpdates(): void
  installUpdate(): void
  canStartAtLogin: boolean
  startAtLogin: boolean
  toggleVisible(): void
  openEqualizer(): void
  updateSettings(patch: Partial<WidgetSettings>): void
  togglePlayer(appId: string): void
  setBrowsers(enabled: boolean): void
  setStartAtLogin(enabled: boolean): void
  openDevicePicker(): void
  openApoEditor(): void
  unlinkApo(): void
  resetPosition(): void
  /** Quits and starts again: the way out if the overlay ever gets stuck. */
  restart(): void
  quit(): void
}

const OPACITY_CHOICES = [0.5, 0.6, 0.75, 0.9]
const DELAY_CHOICES = [3000, 4000, 5000]

function playersMenu(ctx: MenuContext): MenuItemConstructorOptions[] {
  const items: MenuItemConstructorOptions[] = ctx.seenApps.map((appId) => {
    const { name, kind } = classifyPlayer(appId)
    const suffix = kind === 'browser' ? ' (browser)' : kind === 'other' ? ' (not a music app)' : ''
    return {
      label: `${name}${suffix}`,
      type: 'checkbox' as const,
      checked: isPlayerAllowed(appId, ctx.players),
      click: () => ctx.togglePlayer(appId)
    }
  })
  if (items.length === 0) items.push({ label: 'Players show up here once they play something', enabled: false })
  items.push(
    { type: 'separator' },
    {
      label: 'Show browser tabs (SoundCloud, YouTube Music…)',
      type: 'checkbox',
      checked: ctx.players.browsers,
      click: (item) => ctx.setBrowsers(item.checked)
    }
  )
  return items
}

function updateItem(ctx: MenuContext): MenuItemConstructorOptions {
  const status = ctx.update
  switch (status.state) {
    case 'unsupported':
      return { label: 'Updates: only in the installed app', enabled: false }
    case 'checking':
      return { label: 'Checking for updates…', enabled: false }
    case 'latest':
      return { label: `Check for updates (${status.version} is the latest)`, click: () => ctx.checkForUpdates() }
    case 'downloading':
      return { label: `Downloading version ${status.version}… ${status.percent}%`, enabled: false }
    case 'ready':
      return { label: `Restart to update to ${status.version}`, click: () => ctx.installUpdate() }
    case 'available':
      return { label: `Download version ${status.version}…`, click: () => ctx.installUpdate() }
    case 'error':
      return { label: `${status.message}. Try again`, click: () => ctx.checkForUpdates() }
    default:
      return { label: 'Check for updates', click: () => ctx.checkForUpdates() }
  }
}

/** Used for both the tray icon and right-clicking the widget. */
export function buildMenu(ctx: MenuContext): Menu {
  const { settings, eqStatus } = ctx
  const template: MenuItemConstructorOptions[] = [
    { label: `${APP_NAME}, ${APP_CREDIT}`, enabled: false },
    ...(ctx.usage ? [{ label: ctx.usage, enabled: false }] : []),
    { type: 'separator' },
    { label: ctx.visible ? 'Hide overlay' : 'Show overlay', click: () => ctx.toggleVisible() },
    { label: 'Equalizer…', click: () => ctx.openEqualizer() },
    { label: 'Players', submenu: playersMenu(ctx), enabled: ctx.isWindows && !settings.demo },
    { type: 'separator' },
    {
      label: 'Faded opacity',
      submenu: OPACITY_CHOICES.map((value) => ({
        label: `${Math.round(value * 100)}%`,
        type: 'radio' as const,
        checked: Math.abs(settings.idleOpacity - value) < 0.001,
        click: () => ctx.updateSettings({ idleOpacity: value })
      }))
    },
    {
      label: 'Fade after',
      submenu: DELAY_CHOICES.map((value) => ({
        label: `${value / 1000} seconds`,
        type: 'radio' as const,
        checked: settings.idleDelayMs === value,
        click: () => ctx.updateSettings({ idleDelayMs: value })
      }))
    },
    {
      label: 'Visualizer',
      type: 'checkbox',
      checked: settings.visualizer,
      click: (item) => ctx.updateSettings({ visualizer: item.checked })
    },
    {
      label: 'Find missing covers online',
      toolTip: "When a player shares no artwork, look it up by title and artist on Apple's iTunes Search.",
      type: 'checkbox',
      checked: settings.onlineCovers,
      enabled: ctx.isWindows && !settings.demo,
      click: (item) => ctx.updateSettings({ onlineCovers: item.checked })
    },
    {
      label: 'Lyrics',
      toolTip: 'Show the words of the song, in time with the music, from LRCLIB (lrclib.net).',
      type: 'checkbox',
      checked: settings.lyrics,
      click: (item) => ctx.updateSettings({ lyrics: item.checked })
    },
    {
      label: 'Lyrics size',
      submenu: (Object.keys(LYRICS_SIZES) as LyricsSize[]).map((size) => ({
        label: LYRICS_SIZES[size].label,
        type: 'radio' as const,
        checked: settings.lyricsSize === size,
        click: () => ctx.updateSettings({ lyricsSize: size })
      }))
    },
    {
      label: 'See-through lyrics view',
      toolTip: 'The big lyrics view without the card behind it: only the words, over whatever is on screen.',
      type: 'checkbox',
      checked: settings.lyricsSeeThrough,
      click: (item) => ctx.updateSettings({ lyricsSeeThrough: item.checked })
    },
    {
      label: 'Demo tracks',
      type: 'checkbox',
      checked: settings.demo || !ctx.isWindows,
      enabled: ctx.isWindows,
      click: (item) => ctx.updateSettings({ demo: item.checked })
    }
  ]

  if (ctx.canStartAtLogin) {
    template.push({
      label: 'Start with Windows',
      type: 'checkbox',
      checked: ctx.startAtLogin,
      click: (item) => ctx.setStartAtLogin(item.checked)
    })
  }

  if (eqStatus.installed) {
    template.push({
      label: 'Equalizer engine',
      submenu: [
        { label: 'Choose speakers and headphones…', enabled: eqStatus.canOpenEditor, click: () => ctx.openDevicePicker() },
        { label: 'Open Equalizer APO editor', enabled: eqStatus.canOpenEditor, click: () => ctx.openApoEditor() },
        { type: 'separator' },
        { label: `Unlink ${APP_NAME}`, enabled: eqStatus.connected, click: () => ctx.unlinkApo() }
      ]
    })
  }

  template.push(
    { label: 'Reset position', click: () => ctx.resetPosition() },
    { type: 'separator' },
    updateItem(ctx),
    { label: `Restart ${APP_NAME}`, click: () => ctx.restart() },
    { label: `Quit ${APP_NAME}`, click: () => ctx.quit() }
  )
  return Menu.buildFromTemplate(template)
}

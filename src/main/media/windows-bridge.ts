import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process'
import { existsSync } from 'node:fs'
import { createInterface } from 'node:readline'
import { appDisplayName, playerPatterns, type PlayerFilter } from '../../shared/apps'
import type { MediaCommand, MediaSession, PlaybackStatus, RepeatMode } from '../../shared/types'
import { log } from '../log'
import { resourcePath, systemExecutable } from '../paths'
import { cpus } from 'node:os'
import { MediaSource, type CableInfo, type HelperUsage, type RouteResult } from './media-source'

/** Session as printed by resources/media-bridge.ps1. */
export interface RawSession {
  app: string
  title: string
  artist: string
  album: string
  albumArtist: string
  st: number
  pos: number
  start: number
  end: number
  upd: number
  rate: number
  ctl: number
  shuffle: boolean | null
  repeat: number | null
  /** Volume-mixer level 0–1 and mute, or null when the player's audio session wasn't found. */
  vol?: number | null
  mute?: boolean | null
  key: string
}

type BridgeMessage =
  | { t: 'hello'; bridge?: 'exe'; ps?: string; clr?: string; os: string }
  | { t: 'native'; ok: boolean; message?: string; from?: string; ms?: number }
  | { t: 'ready' }
  | { t: 'state'; n: number; s: RawSession | null }
  | { t: 'cover'; key: string; mime: string | null; b64: string | null; why?: string }
  | { t: 'cable'; id: string | null; routing: boolean; bits?: number; why?: string }
  | ({ t: 'routed' } & RouteResult)
  | ({ t: 'unrouted' } & RouteResult)
  | { t: 'restored'; app: string; n: number }
  | { t: 'ack'; cmd: string; ok: boolean }
  | { t: 'error'; message: string }
  | { t: 'fatal'; message: string }
  | { t: 'apps'; ids: string[] }
  | { t: 'usage'; cpuMs?: number; memKb?: number }

/** The filter as the bridge expects it: base64 of {"allow": regex, "block": regex}. */
export function encodeFilter(filter: PlayerFilter): string {
  return Buffer.from(JSON.stringify(playerPatterns(filter)), 'utf8').toString('base64')
}

const STATUS: PlaybackStatus[] = ['closed', 'opened', 'changing', 'stopped', 'playing', 'paused']
const REPEAT: RepeatMode[] = ['none', 'track', 'list']
const YEAR_2000 = 946_684_800_000

export function toMediaSession(raw: RawSession, count: number, receivedAt: number): MediaSession {
  const start = Number.isFinite(raw.start) ? raw.start : 0
  const end = Number.isFinite(raw.end) ? raw.end : 0
  const durationMs = Math.max(0, end - start)
  const position = Math.max(0, (Number.isFinite(raw.pos) ? raw.pos : 0) - start)
  const controls = raw.ctl | 0
  return {
    appId: raw.app ?? '',
    appName: appDisplayName(raw.app ?? ''),
    title: raw.title ?? '',
    artist: raw.artist || raw.albumArtist || '',
    album: raw.album ?? '',
    status: STATUS[raw.st] ?? 'stopped',
    positionMs: durationMs > 0 ? Math.min(position, durationMs) : position,
    durationMs,
    // Players say when they sampled the position; a missing or nonsense time means "now".
    updatedAt: raw.upd > YEAR_2000 && raw.upd <= receivedAt + 5000 ? raw.upd : receivedAt,
    rate: raw.rate > 0 ? raw.rate : 1,
    canPlayPause: (controls & (1 | 2 | 128)) !== 0,
    canNext: (controls & 4) !== 0,
    canPrev: (controls & 8) !== 0,
    canSeek: (controls & 16) !== 0 && durationMs > 0,
    canShuffle: (controls & 32) !== 0,
    canRepeat: (controls & 64) !== 0,
    shuffle: typeof raw.shuffle === 'boolean' ? raw.shuffle : null,
    repeat: raw.repeat === null || raw.repeat === undefined ? null : (REPEAT[raw.repeat] ?? null),
    trackKey: raw.key,
    sessionCount: count,
    volume: typeof raw.vol === 'number' && Number.isFinite(raw.vol) ? Math.min(1, Math.max(0, raw.vol)) : null,
    muted: typeof raw.mute === 'boolean' ? raw.mute : null
  }
}

/** A bridge that hasn't said "ready" by then is stuck (it normally takes a few seconds). */
const READY_TIMEOUT_MS = 45_000
/** The bridge reports its usage every 5 s; this much silence means it hangs. */
const SILENCE_TIMEOUT_MS = 40_000
const WATCHDOG_MS = 5000

/** On quit, the bridge gets this long to finish its last commands before it's killed. */
const STOP_TIMEOUT_MS = 2000

const levelText = (level: number): string => Math.min(1, Math.max(0, level)).toFixed(3)

/** Bridge command names that the UI cares about when a player turns them down. */
const REFUSABLE = new Set<MediaCommand['type']>(['shuffle', 'repeat', 'volume', 'mute'])

export function toCommandLine(command: MediaCommand, timelineStartMs: number): string {
  switch (command.type) {
    case 'toggle':
    case 'play':
    case 'pause':
    case 'next':
    case 'prev':
      return command.type
    case 'cycle-session':
      return 'cycle'
    case 'seek':
      return `seek ${Math.max(0, Math.round(command.positionMs + timelineStartMs))}`
    case 'shuffle':
      return `shuffle ${command.value ? 1 : 0}`
    case 'repeat':
      return `repeat ${Math.max(0, REPEAT.indexOf(command.value))}`
    case 'volume': {
      const level = levelText(command.value)
      return command.app ? `volume ${level} ${Buffer.from(command.app, 'utf8').toString('base64')}` : `volume ${level}`
    }
    case 'mute':
      return `mute ${command.value ? 1 : 0}`
  }
}

/**
 * Runs resources/media-bridge.ps1 in Windows PowerShell and translates its output.
 * The script reads Windows' media sessions, so any player that shows up in the Windows
 * volume flyout (Spotify, Deezer, browser tabs, ...) shows up in the widget.
 */
export class WindowsMediaBridge extends MediaSource {
  private child: ChildProcessWithoutNullStreams | null = null
  private running = false
  private restartTimer: NodeJS.Timeout | null = null
  private restartDelayMs = 1000
  private timelineStartMs = 0
  private filter: PlayerFilter
  private lastCoverWhy = ''
  private launchedAt = 0
  private lastLineAt = 0
  private ready = false
  /** media-bridge.exe couldn't start or died before it was ready: use the PowerShell bridge. */
  private programFailed = false
  private watchdog: NodeJS.Timeout | null = null
  /** The last two usage reports, to work out the CPU share between them. */
  private usageReports: { at: number; cpuMs: number; memKb: number }[] = []

  constructor(filter: PlayerFilter) {
    super()
    this.filter = filter
  }

  /** Changes which apps are shown; applies immediately. */
  setFilter(filter: PlayerFilter): void {
    this.filter = filter
    if (!this.child) return
    try {
      this.child.stdin.write(`filter ${encodeFilter(filter)}\n`)
    } catch (error) {
      console.warn('[media-bridge] could not update the player filter', error)
    }
  }

  checkCable(): void {
    this.write('cable')
  }

  route(endpointId: string): void {
    // Endpoint ids look like {0.0.0.00000000}.{guid}: no spaces.
    if (/^[\w{}.\-#]+$/.test(endpointId)) this.write(`route ${endpointId}`)
  }

  unroute(appId: string): void {
    this.write(appId === '*' ? 'unroute *' : `unroute ${Buffer.from(appId, 'utf8').toString('base64')}`)
  }

  whisperVolume(appId: string, level: number): void {
    this.write(`whisper ${levelText(level)} ${Buffer.from(appId, 'utf8').toString('base64')}`)
  }

  restoreVolume(appId: string, level: number): void {
    this.write(`restore ${levelText(level)} ${Buffer.from(appId, 'utf8').toString('base64')}`)
  }

  private write(line: string): void {
    if (!this.child) return
    try {
      this.child.stdin.write(`${line}\n`)
    } catch (error) {
      console.warn('[media-bridge] could not send', line.split(' ')[0], error)
    }
  }

  start(): void {
    if (this.running) return
    this.running = true
    this.emit('status', { state: 'starting' })
    this.launch()
  }

  /**
   * Closing its input makes the bridge do what it was still sent (a player's volume given back,
   * say), send every routed player back to the default device and exit. Resolves once it has,
   * or once it's been killed for taking longer than STOP_TIMEOUT_MS.
   */
  stop(): Promise<void> {
    this.running = false
    if (this.restartTimer) clearTimeout(this.restartTimer)
    this.restartTimer = null
    if (this.watchdog) clearInterval(this.watchdog)
    this.watchdog = null
    const child = this.child
    this.child = null
    if (!child || child.exitCode !== null) return Promise.resolve()
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (child.exitCode === null) child.kill()
        resolve()
      }, STOP_TIMEOUT_MS)
      child.once('exit', () => {
        clearTimeout(timer)
        resolve()
      })
      try {
        child.stdin.end()
      } catch {
        // already closed
      }
    })
  }

  command(command: MediaCommand): void {
    this.write(toCommandLine(command, this.timelineStartMs))
  }

  /**
   * media-bridge.exe (a small compiled program, about 25 MB of memory), else the same bridge as a
   * PowerShell script (about 90 MB, and seconds to start): a copy of the app built without the
   * program, or one whose program won't start, still works.
   */
  private bridgeCommand(): { file: string; args: string[] } | null {
    const options = [
      // Once a second while music plays (the widget moves the timeline by itself in between;
      // a click on its buttons gets an answer straight away), every 2 s otherwise.
      '-PollMs',
      '1000',
      '-IdlePollMs',
      '2000',
      '-Filter',
      encodeFilter(this.filter)
    ]
    const program = resourcePath('media-bridge.exe')
    if (!this.programFailed && existsSync(program)) return { file: program, args: options }
    const script = resourcePath('media-bridge.ps1')
    if (!existsSync(script)) return null
    const bundled = systemExecutable('System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe')
    const powershell = existsSync(bundled) ? bundled : 'powershell.exe'
    return { file: powershell, args: ['-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', script, ...options] }
  }

  private launch(): void {
    const command = this.bridgeCommand()
    if (!command) {
      this.emit('status', { state: 'error', message: `Missing ${resourcePath('media-bridge.ps1')}` })
      return
    }
    const usingProgram = command.file.toLowerCase().endsWith('media-bridge.exe')

    let child: ChildProcessWithoutNullStreams
    try {
      child = spawn(command.file, command.args, { windowsHide: true })
    } catch (error) {
      if (usingProgram) this.programFailed = true
      this.scheduleRestart(`Couldn't start the media bridge: ${(error as Error).message}`)
      return
    }
    this.child = child
    this.launchedAt = Date.now()
    this.lastLineAt = this.launchedAt
    this.ready = false
    this.usageReports = []
    this.startWatchdog()
    log('bridge', `started (pid ${child.pid ?? '?'})`)
    let stderr = ''
    let fatal: string | null = null

    child.stdin.on('error', () => {
      // EPIPE while the process is exiting; the exit handler restarts it.
    })
    child.stderr.on('data', (chunk: Buffer) => {
      stderr = (stderr + chunk.toString('utf8')).slice(-4000)
    })
    createInterface({ input: child.stdout }).on('line', (line) => {
      const message = this.parse(line)
      if (message?.t === 'fatal') fatal = message.message
      // A bridge the watchdog gave up on may still print a few lines on its way out.
      if (this.child !== child) return
      this.lastLineAt = Date.now()
      if (message) this.handle(message)
    })
    child.on('error', (error) => {
      if (this.child !== child) return
      this.child = null
      // Blocked or damaged (an antivirus, say): the PowerShell bridge from now on.
      if (usingProgram) this.programFailed = true
      this.scheduleRestart(`Couldn't start the media bridge: ${error.message}`)
    })
    child.on('exit', (code) => {
      if (this.child !== child) return
      this.child = null
      if (!this.running) return
      log('bridge', `exited with code ${code}${stderr ? `: ${stderr.trim().split(/\r?\n/).slice(-3).join(' ')}` : ''}`)
      if (fatal || code === 3) {
        // Media controls aren't available on this PC; try again much later.
        this.scheduleRestart(fatal ?? 'Windows media controls are not available.', 60_000, 'unsupported')
        return
      }
      // The program dying before it ever got ready: the PowerShell bridge from now on.
      if (usingProgram && !this.ready) {
        this.programFailed = true
        log('bridge', 'media-bridge.exe stopped before it was ready; using the PowerShell bridge')
      }
      const detail = stderr.trim().split(/\r?\n/).slice(-3).join(' ')
      this.scheduleRestart(detail || `The media bridge stopped (exit code ${code}).`)
    })
  }

  private parse(line: string): BridgeMessage | null {
    const text = line.replace(/^﻿/, '').trim()
    if (!text.startsWith('{')) return null
    try {
      return JSON.parse(text) as BridgeMessage
    } catch {
      return null
    }
  }

  private handle(message: BridgeMessage): void {
    switch (message.t) {
      case 'hello':
        if (message.bridge === 'exe') log('bridge', `media-bridge.exe (.NET ${message.clr ?? '?'}) on Windows ${message.os}`)
        else log('bridge', `Windows PowerShell ${message.ps} on Windows ${message.os}`)
        break
      case 'native':
        if (message.ok) log('bridge', `native helper loaded (${message.from ?? '?'}, ${message.ms ?? '?'} ms)`)
        else log('bridge', `no native helper: ${message.message ?? ''}`)
        break
      case 'ready':
        this.ready = true
        this.restartDelayMs = 1000
        log('bridge', `ready after ${Date.now() - this.launchedAt} ms`)
        this.emit('status', { state: 'ready' })
        break
      case 'state':
        if (!message.s) {
          this.timelineStartMs = 0
          this.emit('session', null)
        } else {
          this.timelineStartMs = Number.isFinite(message.s.start) ? message.s.start : 0
          this.emit('session', toMediaSession(message.s, message.n, Date.now()))
        }
        break
      case 'cover':
        if (!message.b64 && message.why && message.why !== this.lastCoverWhy) {
          this.lastCoverWhy = message.why
          console.info('[media-bridge] no artwork:', message.why)
        }
        this.emit('cover', {
          trackKey: message.key,
          dataUrl: message.b64 && message.mime ? `data:${message.mime};base64,${message.b64}` : null,
          source: 'player'
        })
        break
      case 'cable': {
        const cable: CableInfo = {
          id: typeof message.id === 'string' && message.id ? message.id : null,
          routing: message.routing === true,
          bits: typeof message.bits === 'number' && message.bits > 0 ? message.bits : null
        }
        if (message.why) cable.why = message.why
        const found = cable.id ? `found${cable.bits ? ` (${cable.bits}-bit)` : ''}` : 'not found'
        log('bridge', `VB-CABLE ${found}, per-app routing ${cable.routing ? 'available' : `unavailable${message.why ? `: ${message.why}` : ''}`}`)
        this.emit('cable', cable)
        break
      }
      case 'routed':
      case 'unrouted': {
        const result: RouteResult = { app: String(message.app ?? ''), n: Number(message.n) || 0 }
        if (message.why) result.why = String(message.why)
        if (message.exited) result.exited = true
        log('bridge', `${message.t} ${result.app}: ${result.n} process(es)${result.why ? `, ${result.why}` : ''}${result.exited ? ' (it quit)' : ''}`)
        this.emit(message.t, result)
        break
      }
      case 'restored': {
        const result: RouteResult = { app: String(message.app ?? ''), n: Number(message.n) || 0 }
        log('bridge', `restored ${result.app}: ${result.n} audio session(s)`)
        this.emit('restored', result)
        break
      }
      case 'error':
        log('bridge', `error: ${message.message}`)
        break
      case 'fatal':
        this.emit('status', { state: 'unsupported', message: message.message })
        break
      case 'ack':
        if (!message.ok) {
          console.info(`[media-bridge] the player ignored "${message.cmd}"`)
          if (REFUSABLE.has(message.cmd as MediaCommand['type'])) this.emit('refused', message.cmd as MediaCommand['type'])
        }
        break
      case 'usage':
        if (typeof message.cpuMs === 'number' && typeof message.memKb === 'number') {
          this.usageReports = [...this.usageReports.slice(-1), { at: Date.now(), cpuMs: message.cpuMs, memKb: message.memKb }]
        }
        break
      case 'apps':
        if (Array.isArray(message.ids)) this.emit('apps', message.ids.filter((id) => typeof id === 'string'))
        break
    }
  }

  get helperUsage(): HelperUsage | null {
    const last = this.usageReports.at(-1)
    const previous = this.usageReports.length > 1 ? this.usageReports[0] : undefined
    if (!this.child || !last) return null
    let cpuPercent = 0
    if (previous && last.at > previous.at) {
      cpuPercent = Math.max(0, ((last.cpuMs - previous.cpuMs) / (last.at - previous.at)) * 100) / Math.max(1, cpus().length)
    }
    return { cpuPercent, memoryMb: last.memKb / 1024 }
  }

  /**
   * A bridge can hang without exiting: a player that stops answering Windows' media calls, or
   * Windows' media service not being ready right after sign-in. Without this, the widget would
   * say "Looking for players…" forever. Kill it and start a new one.
   */
  private startWatchdog(): void {
    if (this.watchdog) return
    this.watchdog = setInterval(() => {
      const child = this.child
      if (!child || !this.running) return
      const now = Date.now()
      let reason: string | null = null
      if (!this.ready && now - this.launchedAt > READY_TIMEOUT_MS) reason = "The media bridge didn't start in time."
      else if (now - this.lastLineAt > SILENCE_TIMEOUT_MS) reason = 'The media bridge stopped answering.'
      if (!reason) return
      log('bridge', `${reason} Restarting it.`)
      this.child = null
      try {
        child.kill()
      } catch {
        // already gone
      }
      this.scheduleRestart(reason, 500)
    }, WATCHDOG_MS)
    this.watchdog.unref()
  }

  private scheduleRestart(reason: string, delayMs?: number, state: 'error' | 'unsupported' = 'error'): void {
    if (!this.running) return
    this.emit('status', { state, message: reason })
    this.emit('session', null)
    const delay = delayMs ?? this.restartDelayMs
    this.restartDelayMs = Math.min(this.restartDelayMs * 2, 30_000)
    if (this.restartTimer) clearTimeout(this.restartTimer)
    this.restartTimer = setTimeout(() => {
      this.restartTimer = null
      if (this.running) this.launch()
    }, delay)
  }
}

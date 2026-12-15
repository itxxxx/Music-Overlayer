import { net } from 'electron'
import type { LyricLine, LyricsCredit } from '../../shared/types'
import { normalizeForMatch } from './artwork-lookup'
import { clip, MAX_LINES, parseLrc, plainLines, type ProviderLyrics, type ProviderQuery } from './lyrics-format'

/**
 * Finds a song's lyrics on Unison (https://unison.boidu.dev/docs), the community-synced lyrics
 * database Better Lyrics reads from: no key, free for a project that isn't sold. Its terms ask
 * for a credit to Unison and to the person who submitted the lyrics, both linked: see `credit`.
 */

const API = 'https://unison.betterlyrics.org'
const TIMEOUT_MS = 8000
/** Unison allows 600 requests a minute per IP: far fewer than this ever happen. */
const MIN_GAP_MS = 300
/** A lookup still being matched (503): asked again at most this many times, this long apart at most. */
const PENDING_RETRIES = 2
const PENDING_WAIT_MAX_MS = 3000
const CACHE_SIZE = 100
/** An answer is used as it is for this long; after that, Unison is asked whether it changed (ETag). */
const FRESH_MS = 6 * 3600_000

interface UnisonSubmitter {
  keyId?: string
  displayName?: string
}

interface UnisonRecord {
  videoId?: string
  song?: string
  artist?: string
  album?: string
  duration?: number
  lyrics?: string
  format?: string
  syncType?: string
  instrumental?: boolean
  submitter?: UnisonSubmitter | null
}

interface CacheEntry {
  lyrics: ProviderLyrics | null
  etag: string | null
  at: number
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

/** "2:30.140", "1:02:30.5", "12.345s", "1234ms", "12.5": milliseconds, or null. */
export function ttmlTime(value: string | undefined): number | null {
  if (!value) return null
  const text = value.trim()
  let match = /^(\d+(?:\.\d+)?)ms$/.exec(text)
  if (match) return Math.round(Number(match[1]))
  match = /^(\d+(?:\.\d+)?)s?$/.exec(text)
  if (match) return Math.round(Number(match[1]) * 1000)
  match = /^(?:(\d+):)?(\d{1,2}):(\d{1,2}(?:\.\d+)?)$/.exec(text)
  if (match) return Math.round(((Number(match[1] ?? 0) * 60 + Number(match[2])) * 60 + Number(match[3])) * 1000)
  return null
}

function decodeEntities(text: string): string {
  return text.replace(/&(#x[0-9a-f]+|#\d+|amp|lt|gt|quot|apos);/gi, (whole, entity: string) => {
    const name = entity.toLowerCase()
    if (name === 'amp') return '&'
    if (name === 'lt') return '<'
    if (name === 'gt') return '>'
    if (name === 'quot') return '"'
    if (name === 'apos') return "'"
    const code = name.startsWith('#x') ? parseInt(name.slice(2), 16) : parseInt(name.slice(1), 10)
    return Number.isFinite(code) && code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : whole
  })
}

function attribute(tag: string, name: string): string | undefined {
  const match = new RegExp(`\\s${name}\\s*=\\s*("([^"]*)"|'([^']*)')`, 'i').exec(tag)
  return match ? (match[2] ?? match[3]) : undefined
}

function tidy(text: string): string {
  return decodeEntities(text).replace(/\s+/g, ' ').trim()
}

/**
 * TTML (Apple Music's timed lyrics, as Unison stores them): each <p begin> is a line, its words
 * in <span>s. Background vocals (a span with ttm:role="x-bg") go in brackets after the line's
 * own words. A <div begin> moves the lines in it. No DOM in the main process: a small walk over
 * the tags.
 */
export function parseTtml(ttml: string): LyricLine[] {
  const lines: LyricLine[] = []
  const tags = /<(\/?)([a-z][\w:.-]*)([^>]*?)(\/?)>|([^<]+)/gi
  let divOffset = 0
  let line: { start: number; main: string; background: string } | null = null
  // One entry per open <span> inside a line: whether it's a background vocal.
  const spans: boolean[] = []
  let match: RegExpExecArray | null
  while ((match = tags.exec(ttml))) {
    const [, closing, rawName, attributes, selfClosing, text] = match
    if (text !== undefined) {
      if (line) {
        if (spans.includes(true)) line.background += text
        else line.main += text
      }
      continue
    }
    const name = rawName.toLowerCase().replace(/^.*:/, '')
    if (name === 'div') {
      if (!closing) divOffset = ttmlTime(attribute(attributes, 'begin')) ?? 0
      else divOffset = 0
    } else if (name === 'p') {
      if (!closing && !selfClosing) {
        const start = ttmlTime(attribute(attributes, 'begin'))
        line = start === null ? null : { start: start + divOffset, main: '', background: '' }
        spans.length = 0
      } else if (closing && line) {
        const main = tidy(line.main)
        const background = tidy(line.background).replace(/^\(|\)$/g, '')
        const words = background ? (main ? `${main} (${background})` : `(${background})`) : main
        lines.push({ timeMs: Math.max(0, line.start), text: clip(words) })
        line = null
      }
    } else if (name === 'span' && line && !selfClosing) {
      if (closing) spans.pop()
      else spans.push(/x-bg/i.test(attribute(attributes, 'ttm:role') ?? attribute(attributes, 'role') ?? ''))
    } else if (name === 'br' && line) {
      if (spans.includes(true)) line.background += ' '
      else line.main += ' '
    }
  }
  return lines.sort((a, b) => a.timeMs - b.timeMs).slice(0, MAX_LINES)
}

/** The song's length from the TTML's <body dur>, in seconds, or null. */
function ttmlDuration(ttml: string): number | null {
  const body = /<body\b[^>]*>/i.exec(ttml)
  const ms = body ? ttmlTime(attribute(body[0], 'dur')) : null
  return ms && ms > 0 ? ms / 1000 : null
}

function lyricsOf(record: UnisonRecord): ProviderLyrics | null {
  const text = typeof record.lyrics === 'string' ? record.lyrics : ''
  const format = (record.format ?? '').toLowerCase()
  const syncType = (record.syncType ?? '').toLowerCase()
  const instrumental = record.instrumental === true || syncType === 'instrumental'
  let lines: LyricLine[] = []
  let synced = false
  if (!instrumental) {
    if (format === 'ttml') {
      lines = parseTtml(text)
      synced = lines.length > 0
    } else if (format === 'lrc') {
      lines = parseLrc(text)
      synced = lines.length > 0
    }
    if (!synced) {
      // Plain text, or a timed format that couldn't be read: the words without times.
      const plain = format === 'plain' || !format ? text : tidy(text.replace(/<br\s*\/?>/gi, '\n').replace(/<[^>]+>/g, ''))
      lines = plainLines(plain)
    }
    if (!lines.some((line) => line.text)) return null
  }

  const videoId = record.videoId?.trim()
  const credit: LyricsCredit = { source: 'Unison' }
  if (videoId) credit.sourceUrl = `${API}/song/${encodeURIComponent(videoId)}`
  const submitter = record.submitter
  if (submitter?.displayName?.trim()) {
    credit.by = submitter.displayName.trim()
    if (submitter.keyId?.trim()) credit.byUrl = `${API}/curator/${encodeURIComponent(submitter.keyId.trim())}`
  }
  const durationS =
    typeof record.duration === 'number' && record.duration > 0 ? record.duration : format === 'ttml' ? ttmlDuration(text) : null
  return {
    instrumental,
    synced: instrumental ? false : synced,
    lines: instrumental ? [] : lines,
    title: record.song ?? '',
    artist: record.artist ?? '',
    durationS,
    credit
  }
}

export class UnisonLyrics {
  private readonly cache = new Map<string, CacheEntry>()
  private readonly pending = new Map<string, Promise<ProviderLyrics | null>>()
  private lastRequestAt = 0
  private readonly userAgent: string

  constructor(userAgent: string) {
    this.userAgent = userAgent
  }

  /** null when Unison has nothing for it (404); throws on network or server errors. */
  find(query: ProviderQuery): Promise<ProviderLyrics | null> {
    const song = query.title.trim()
    const artist = query.artist.trim()
    if (!song || !artist) return Promise.resolve(null)
    const key = `${normalizeForMatch(song)}|${normalizeForMatch(artist)}|${query.seconds > 0 ? Math.round(query.seconds) : 0}`
    const hit = this.cache.get(key)
    if (hit && Date.now() - hit.at < FRESH_MS) {
      // Keep recently used entries at the end, so the oldest are dropped first.
      this.cache.delete(key)
      this.cache.set(key, hit)
      return Promise.resolve(hit.lyrics)
    }
    const running = this.pending.get(key)
    if (running) return running
    const params: Record<string, string> = { song, artist }
    if (query.album.trim()) params.album = query.album.trim()
    if (query.seconds > 0) params.duration = String(Math.round(query.seconds))
    const lookup = this.lookUp(params, hit ?? null)
      .then((entry) => {
        this.cache.delete(key)
        this.cache.set(key, entry)
        while (this.cache.size > CACHE_SIZE) this.cache.delete(this.cache.keys().next().value as string)
        return entry.lyrics
      })
      .finally(() => this.pending.delete(key))
    this.pending.set(key, lookup)
    return lookup
  }

  private async lookUp(params: Record<string, string>, stale: CacheEntry | null): Promise<CacheEntry> {
    const url = `${API}/lyrics?${new URLSearchParams(params).toString()}`
    for (let attempt = 0; ; attempt++) {
      const wait = this.lastRequestAt + MIN_GAP_MS - Date.now()
      if (wait > 0) await delay(wait)
      this.lastRequestAt = Date.now()
      const headers: Record<string, string> = { Accept: 'application/json', 'User-Agent': this.userAgent }
      // Unison asks apps to check a copy they have instead of downloading it again.
      if (stale?.etag) headers['If-None-Match'] = stale.etag
      const response = await net.fetch(url, { signal: AbortSignal.timeout(TIMEOUT_MS), headers })
      if (response.status === 304 && stale) return { ...stale, at: Date.now() }
      if (response.status === 404) return { lyrics: null, etag: null, at: Date.now() }
      if (response.status === 503 && attempt < PENDING_RETRIES) {
        // Still matching the song (LOOKUP_PENDING): wait as it asks, a few seconds at most.
        const after = Number(response.headers.get('retry-after'))
        await delay(Number.isFinite(after) && after > 0 ? Math.min(PENDING_WAIT_MAX_MS, after * 1000) : 1000)
        continue
      }
      if (!response.ok) throw new Error(`Unison answered ${response.status}`)
      const body = (await response.json()) as { success?: boolean; data?: UnisonRecord }
      if (!body.success || !body.data) return { lyrics: null, etag: null, at: Date.now() }
      return { lyrics: lyricsOf(body.data), etag: response.headers.get('etag'), at: Date.now() }
    }
  }
}
